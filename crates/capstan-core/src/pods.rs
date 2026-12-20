//! Finding the pod behind a name: a pod, or one running pod of a workload
//! or a Service (`deployment/api`, `svc/api`), for `pod.exec` and
//! `port.forward`.

use kube::api::ListParams;
use serde_json::Value;
use windlass_core::action::ActionError;

use crate::ops::{Conn, kube_error};

/// What a name points at: a pod, a workload or a Service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// `Pod`, `Service`, `Deployment`, ...
    pub kind: String,
    pub name: String,
}

impl Named {
    /// `api-7d9f` (a pod), `pod/api-7d9f`, `svc/api`, `deployment/api`.
    pub fn parse(text: &str) -> Result<Self, ActionError> {
        let text = text.trim();
        let (kind, name) = match text.split_once('/') {
            Some((kind, name)) => {
                let def = crate::kinds::builtin(kind).ok_or_else(|| {
                    ActionError::invalid_input(format!(
                        "{kind:?}: expected a pod, or service/, deployment/, statefulset/, \
                         daemonset/, replicaset/ or job/ and a name"
                    ))
                })?;
                (def.kind().to_owned(), name)
            }
            None => ("Pod".to_owned(), text),
        };
        if name.is_empty() {
            return Err(ActionError::invalid_input("name the pod (or kind/name)"));
        }
        Ok(Self {
            kind,
            name: name.to_owned(),
        })
    }

    /// `pod/api-7d9f`, `service/api`.
    pub fn label(&self) -> String {
        format!("{}/{}", self.kind.to_ascii_lowercase(), self.name)
    }
}

/// A pod picked for a call (as JSON: the fake API's pods are partial),
/// and the Service that led to it.
#[derive(Debug, Clone)]
pub struct Picked {
    pub pod: Value,
    pub service: Option<Value>,
}

impl Picked {
    pub fn name(&self) -> String {
        text(&self.pod, "/metadata/name").to_owned()
    }
}

fn text<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Whether the pod runs and isn't being deleted (a forward stops when
/// that ends).
pub fn is_running(pod: &Value) -> bool {
    pod.pointer("/metadata/deletionTimestamp").is_none() && text(pod, "/status/phase") == "Running"
}

fn ready(pod: &Value) -> bool {
    pod.pointer("/status/conditions")
        .and_then(Value::as_array)
        .is_some_and(|c| {
            c.iter()
                .any(|c| text(c, "/type") == "Ready" && text(c, "/status") == "True")
        })
}

async fn get(conn: &Conn, kind: &str, ns: &str, name: &str) -> Result<Value, ActionError> {
    let kind = crate::kinds::builtin(kind)
        .ok_or_else(|| ActionError::internal(format!("no {kind} kind")))?;
    let object = conn
        .api(&kind, Some(ns))
        .get(name)
        .await
        .map_err(kube_error)?;
    serde_json::to_value(object).map_err(|e| ActionError::internal(e.to_string()))
}

/// A pod, as JSON.
pub async fn get_pod(conn: &Conn, ns: &str, name: &str) -> Result<Value, ActionError> {
    get(conn, "Pod", ns, name).await
}

/// The pod `named` points at in `ns`: the pod itself, or the first ready
/// (else running) pod, by name, that a workload's or Service's selector
/// matches.
pub async fn pick(conn: &Conn, ns: &str, named: &Named) -> Result<Picked, ActionError> {
    if named.kind == "Pod" {
        let pod = get_pod(conn, ns, &named.name).await?;
        return Ok(Picked { pod, service: None });
    }
    let (labels, service) = if named.kind == "Service" {
        let service = get(conn, "Service", ns, &named.name).await?;
        let labels = service
            .pointer("/spec/selector")
            .and_then(Value::as_object)
            .filter(|s| !s.is_empty())
            .cloned()
            .ok_or_else(|| {
                ActionError::invalid_input(format!(
                    "service/{} has no pod selector: name a pod instead",
                    named.name
                ))
            })?;
        (labels, Some(service))
    } else {
        let kind = conn.kind(&named.kind).await?;
        let object = conn
            .api(&kind, Some(ns))
            .get(&named.name)
            .await
            .map_err(kube_error)?;
        let labels = object
            .data
            .pointer("/spec/selector/matchLabels")
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| {
                ActionError::invalid_input(format!(
                    "{} has no pod selector (spec.selector.matchLabels)",
                    named.label()
                ))
            })?;
        (labels, None)
    };
    let selector = labels
        .iter()
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(",");
    let kind = crate::kinds::builtin("Pod").ok_or_else(|| ActionError::internal("no Pod kind"))?;
    let list = conn
        .api(&kind, Some(ns))
        .list(&ListParams::default().labels(&selector))
        .await
        .map_err(kube_error)?;
    let mut pods: Vec<Value> = list
        .items
        .into_iter()
        .filter_map(|p| serde_json::to_value(p).ok())
        .filter(is_running)
        .collect();
    pods.sort_by(|a, b| {
        ready(b)
            .cmp(&ready(a))
            .then_with(|| text(a, "/metadata/name").cmp(text(b, "/metadata/name")))
    });
    let pod = pods
        .into_iter()
        .next()
        .ok_or_else(|| ActionError::not_found(format!("{} has no running pod", named.label())))?;
    Ok(Picked { pod, service })
}

/// The pod's containers, in order.
pub fn containers(pod: &Value) -> Vec<&Value> {
    pod.pointer("/spec/containers")
        .and_then(Value::as_array)
        .map(|c| c.iter().collect())
        .unwrap_or_default()
}

/// The container a call runs in: `wanted`, else the pod's default
/// (`kubectl.kubernetes.io/default-container`), else its first.
pub fn container(pod: &Value, wanted: Option<&str>) -> Result<String, ActionError> {
    let names: Vec<String> = containers(pod)
        .iter()
        .map(|c| text(c, "/name").to_owned())
        .collect();
    let pod_name = text(pod, "/metadata/name");
    if let Some(wanted) = wanted {
        return if names.iter().any(|n| n == wanted) {
            Ok(wanted.to_owned())
        } else {
            Err(ActionError::invalid_input(format!(
                "pod {pod_name} has no container {wanted:?} (it has {})",
                names.join(", ")
            )))
        };
    }
    let default = pod
        .pointer("/metadata/annotations/kubectl.kubernetes.io~1default-container")
        .and_then(Value::as_str)
        .filter(|d| names.iter().any(|n| n == d))
        .map(str::to_owned);
    default
        .or_else(|| names.first().cloned())
        .ok_or_else(|| ActionError::failed(format!("pod {pod_name} has no containers")))
}

#[cfg(test)]
mod contract {
    #![allow(clippy::unwrap_used)]

    use super::Named;

    /// Other apps match running forwards by `capstan_api::target_label`:
    /// it must spell every target as `port.forward` reports it.
    #[test]
    fn the_contracts_labels_are_capstans() {
        for kind in [
            "pod",
            "pods",
            "po",
            "service",
            "services",
            "svc",
            "Service",
            "deployment",
            "deployments",
            "deploy",
            "statefulset",
            "statefulsets",
            "sts",
            "daemonset",
            "daemonsets",
            "ds",
            "replicaset",
            "replicasets",
            "rs",
            "job",
            "jobs",
        ] {
            let text = format!("{kind}/api");
            assert_eq!(
                capstan_api::target_label(&text),
                Some(Named::parse(&text).unwrap().label()),
                "{text}"
            );
        }
        assert_eq!(
            capstan_api::target_label("api-7d9f"),
            Some(Named::parse("api-7d9f").unwrap().label())
        );
    }
}
