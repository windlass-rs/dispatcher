//! `pod.exec`: a command in a container, non-interactive, through kube's
//! exec stream. Output is bounded (each stream is cut at a size, the rest
//! drained and dropped), the call is bounded in time, and what comes back
//! is masked: the values of every Secret the pod references, and
//! credential-looking `NAME=value` lines ([`crate::mask::mask_text`]).

use std::time::Duration;

use base64::Engine as _;
use futures::FutureExt as _;
use kube::api::{AttachParams, AttachedProcess};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use windlass_core::action::ActionError;

use crate::ops::{Conn, kube_error};

/// What one stream kept: at most `max` bytes, and whether more came.
#[derive(Debug, Default)]
struct Kept {
    bytes: Vec<u8>,
    truncated: bool,
}

async fn keep(mut reader: impl AsyncRead + Unpin, max: usize) -> Kept {
    let mut kept = Kept::default();
    let mut buf = vec![0_u8; 16 * 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = max.saturating_sub(kept.bytes.len());
                if n > room {
                    kept.truncated = true;
                }
                kept.bytes.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    kept
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// It exited with this code.
    Exited(i32),
    /// It never ran, or the cluster said something else went wrong.
    Failed(String),
    /// The time ran out first.
    TimedOut,
}

/// What a command printed (unmasked: the caller masks) and how it ended.
#[derive(Debug)]
pub struct Ran {
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub ending: Ending,
}

/// The exit code in an exec's final status.
fn ending(status: Option<k8s_openapi::apimachinery::pkg::apis::meta::v1::Status>) -> Ending {
    let Some(status) = status else {
        return Ending::Failed("the connection closed before the command's exit status".into());
    };
    if status.status.as_deref() == Some("Success") {
        return Ending::Exited(0);
    }
    if status.reason.as_deref() == Some("NonZeroExitCode")
        && let Some(code) = status
            .details
            .as_ref()
            .and_then(|d| d.causes.as_ref())
            .and_then(|c| c.iter().find(|c| c.reason.as_deref() == Some("ExitCode")))
            .and_then(|c| c.message.as_deref())
            .and_then(|m| m.trim().parse().ok())
    {
        return Ending::Exited(code);
    }
    Ending::Failed(
        status
            .message
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "the command failed".into()),
    )
}

/// One command to run.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    pub pod: &'a str,
    pub container: &'a str,
    pub command: &'a [String],
    pub stdin: Option<&'a str>,
    pub timeout: Duration,
    /// The most bytes kept of stdout, and of stderr.
    pub max: usize,
}

/// Runs a [`Call`] in namespace `ns`.
pub async fn run(conn: &Conn, ns: &str, call: Call<'_>) -> Result<Ran, ActionError> {
    let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
        kube::Api::namespaced(conn.client.clone(), ns);
    let params = AttachParams::default()
        .container(call.container)
        .stdin(call.stdin.is_some())
        .stdout(true)
        .stderr(true)
        .max_stdout_buf_size(64 * 1024)
        .max_stderr_buf_size(64 * 1024);
    let started = tokio::time::Instant::now();
    let attached = tokio::time::timeout(
        call.timeout,
        pods.exec(call.pod, call.command.to_vec(), &params),
    )
    .await
    .map_err(|_| {
        ActionError::transport(format!(
            "the cluster didn't start the command within {} s",
            call.timeout.as_secs()
        ))
    })?
    .map_err(kube_error)?;
    let left = call.timeout.saturating_sub(started.elapsed());
    Ok(collect(attached, call.stdin, left, call.max).await)
}

async fn collect(
    mut attached: AttachedProcess,
    stdin: Option<&str>,
    timeout: Duration,
    max: usize,
) -> Ran {
    let status = attached.take_status();
    // The streams are read on their own tasks: they end when the process
    // does, or when it is aborted at the timeout, keeping what came.
    let out = attached.stdout().map(|r| tokio::spawn(keep(r, max)));
    let err = attached.stderr().map(|r| tokio::spawn(keep(r, max)));
    let writer = attached.stdin();
    let input = stdin.map(str::to_owned);
    let finish = async move {
        if let (Some(mut writer), Some(input)) = (writer, input) {
            let _ = writer.write_all(input.as_bytes()).await;
            // Closing stdin tells the command its input ended.
            let _ = writer.shutdown().await;
        }
        match status {
            Some(s) => s.await,
            None => None,
        }
    };
    let ending = match tokio::time::timeout(timeout, finish).await {
        Ok(status) => ending(status),
        Err(_) => {
            // Closes the stream; the command may go on in the container
            // until it ends by itself.
            attached.abort();
            Ending::TimedOut
        }
    };
    let joined = |task: Option<tokio::task::JoinHandle<Kept>>| async move {
        match task {
            Some(t) => t.await.unwrap_or_default(),
            None => Kept::default(),
        }
    };
    let (out, err) = tokio::join!(joined(out), joined(err));
    drop(attached);
    Ran {
        stdout: String::from_utf8_lossy(&out.bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err.bytes).into_owned(),
        truncated: out.truncated || err.truncated,
        ending,
    }
}

/// Every value the output of a command in `pod` must not show: the
/// decoded values of the Secrets the pod references (env, envFrom,
/// volumes; those Capstan may read), and its credential-looking literal
/// env values. Values shorter than 4 characters are left out (they would
/// mask ordinary text).
pub async fn secret_values(conn: &Conn, ns: &str, pod: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut literals: Vec<String> = Vec::new();
    for c in crate::pods::containers(pod) {
        for var in c.get("env").and_then(Value::as_array).into_iter().flatten() {
            if let Some(s) = var
                .pointer("/valueFrom/secretKeyRef/name")
                .and_then(Value::as_str)
            {
                names.push(s.to_owned());
            }
            let name = var.get("name").and_then(Value::as_str).unwrap_or_default();
            if crate::mask::is_credential_name(name)
                && let Some(v) = var.get("value").and_then(Value::as_str)
            {
                literals.push(v.to_owned());
            }
        }
        for from in c
            .get("envFrom")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(s) = from.pointer("/secretRef/name").and_then(Value::as_str) {
                names.push(s.to_owned());
            }
        }
    }
    for volume in pod
        .pointer("/spec/volumes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(s) = volume.pointer("/secret/secretName").and_then(Value::as_str) {
            names.push(s.to_owned());
        }
        for source in volume
            .pointer("/projected/sources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(s) = source.pointer("/secret/name").and_then(Value::as_str) {
                names.push(s.to_owned());
            }
        }
    }
    names.sort();
    names.dedup();
    let Some(kind) = crate::kinds::builtin("Secret") else {
        return literals;
    };
    let api = conn.api(&kind, Some(ns));
    let reads = names.iter().map(|name| {
        let api = api.clone();
        async move { api.get(name).await.ok() }.boxed()
    });
    let mut values = literals;
    for secret in futures::future::join_all(reads).await.into_iter().flatten() {
        for v in secret
            .data
            .get("data")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|m| m.values())
        {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(v.as_str().unwrap_or_default())
                .unwrap_or_default();
            if let Ok(text) = String::from_utf8(bytes) {
                // A multi-line value (a key file) shows up line by line.
                values.push(text.trim().to_owned());
                values.extend(text.lines().map(|l| l.trim().to_owned()));
            }
        }
    }
    values.retain(|v| v.chars().count() >= 4);
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    values.dedup();
    values
}
