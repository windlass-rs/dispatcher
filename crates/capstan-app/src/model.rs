//! What the window shows, as plain data: the kinds it browses, a context's
//! badge, a list as the table view's columns and rows (health dots,
//! sortable ages), an object's facts, which verbs a kind has, the confirm
//! texts and the exec command line. Pure functions, tested here; the views draw them.

use capstan_core::actions::{ContextRow, TableOutput};
use gpui::{SharedString, px};
use serde_json::Value;
use windlass_ui::{
    chip::Tone,
    table::{Cell, Column, Row},
};

/// A kind in the browser's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    /// The list's label.
    pub label: &'static str,
    /// What `resource.list` and the other actions take.
    pub arg: &'static str,
    /// The object kind (`table::columns`' key, `kind/name` prefixes).
    pub kind: &'static str,
    /// Lives in a namespace.
    pub namespaced: bool,
}

const fn kind(label: &'static str, arg: &'static str, kind: &'static str) -> Kind {
    Kind {
        label,
        arg,
        kind,
        namespaced: true,
    }
}

/// The kinds the browser lists, in order.
pub const KINDS: &[Kind] = &[
    kind("Pods", "pods", "Pod"),
    kind("Deployments", "deployments", "Deployment"),
    kind("StatefulSets", "statefulsets", "StatefulSet"),
    kind("Jobs", "jobs", "Job"),
    kind("Services", "services", "Service"),
    kind("Ingresses", "ingresses", "Ingress"),
    kind("ConfigMaps", "configmaps", "ConfigMap"),
    kind("Secrets", "secrets", "Secret"),
    Kind {
        label: "Nodes",
        arg: "nodes",
        kind: "Node",
        namespaced: false,
    },
    kind("Events", "events", "Event"),
];

/// What a context's badge says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    /// Not prod: no badge.
    None,
    /// Tagged `prod` (or `production`) in capstan.toml: red.
    Prod,
    /// Prod by its name or server URL (or `unknown_is_prod`, or an unusable
    /// capstan.toml), not by a tag: yellow, until the user tags it.
    LooksProd,
}

impl Badge {
    pub fn of(row: &ContextRow) -> Self {
        if !row.prod {
            Badge::None
        } else if row
            .tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("prod") || t.eq_ignore_ascii_case("production"))
        {
            Badge::Prod
        } else {
            Badge::LooksProd
        }
    }

    /// The badge's text, if any.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Badge::None => None,
            Badge::Prod => Some("PROD"),
            Badge::LooksProd => Some("PROD?"),
        }
    }
}

/// A cluster's server, as the picker shows it (the URL without a trailing
/// slash).
pub fn server_label(row: &ContextRow) -> String {
    row.server.trim_end_matches('/').to_owned()
}

/// A list's columns, from the action's headers (in its order). An event
/// list hides its NAME (a generated hash): the object, reason and message
/// say what happened.
pub fn shown_columns(table: &TableOutput) -> Vec<usize> {
    (0..table.columns.len())
        .filter(|&ix| !(table.kind == "Event" && table.columns[ix] == "NAME"))
        .collect()
}

/// `UP-TO-DATE` as a column title: `Up-to-date`.
fn title_case(header: &str) -> String {
    let lower = header.to_ascii_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

/// The column the rest of the width goes to.
fn flex_column(table: &TableOutput) -> Option<&str> {
    [
        "MESSAGE", "IMAGES", "NODE", "PORTS", "HOSTS", "ROLES", "NAME",
    ]
    .into_iter()
    .find(|c| table.columns.iter().any(|h| h == c))
}

/// The table view's columns for `table`: numbers right-aligned, identifiers
/// in mono, ages muted.
pub fn columns_of(table: &TableOutput) -> Vec<Column> {
    let flex = flex_column(table);
    shown_columns(table)
        .into_iter()
        .map(|ix| {
            let header = table.columns[ix].as_str();
            let mut col = Column::new(title_case(header));
            col = match header {
                "NAME" => col.min_width(px(180.)).max_width(px(420.)),
                "NAMESPACE" => col.mono().muted(),
                "READY" | "COMPLETIONS" => col.mono(),
                "RESTARTS" | "UP-TO-DATE" | "AVAILABLE" | "DATA" | "DESIRED" | "CURRENT" => {
                    col.numeric()
                }
                "AGE" | "LAST SCHEDULE" => col.numeric().muted(),
                "IMAGES" | "CLUSTER-IP" | "PORTS" | "VERSION" | "HOSTS" | "NODE" | "OBJECT" => {
                    col.mono().muted()
                }
                "MESSAGE" => col.muted(),
                "TYPE" if table.kind == "Event" => col.min_width(px(110.)),
                _ => col,
            };
            if Some(header) == flex {
                col = col.flex().min_width(px(180.)).max_width(px(4000.));
            }
            col
        })
        .collect()
}

/// The id a row is known by: `namespace/name` (or the name).
pub fn row_id(picked: &Picked) -> SharedString {
    match &picked.namespace {
        Some(ns) => format!("{ns}/{}", picked.name).into(),
        None => picked.name.clone().into(),
    }
}

/// The table view's rows for `table` (listed as `kind`), in the action's
/// order: the name with a health dot, ages sortable by their length.
pub fn rows_of(table: &TableOutput, kind: &'static Kind) -> Vec<Row> {
    let shown = shown_columns(table);
    (0..table.rows.len())
        .map(|row| {
            let cells = &table.rows[row];
            let tone = health(&table.kind, &table.columns, cells).map(|(tone, _)| tone);
            let id = picked(table, kind, row)
                .map_or_else(|| SharedString::from(format!("row-{row}")), |p| row_id(&p));
            let cells = shown
                .iter()
                .map(|&ix| {
                    let header = table.columns[ix].as_str();
                    let text = cells.get(ix).cloned().unwrap_or_default();
                    let mut cell = Cell::new(text.clone());
                    match header {
                        "NAME" => {
                            cell = cell.strong();
                            if let Some(tone) = tone {
                                cell = cell.dot(tone);
                            }
                        }
                        "TYPE" if table.kind == "Event" => {
                            cell = cell.dot(if text == "Warning" {
                                Tone::Accent
                            } else {
                                Tone::Neutral
                            });
                        }
                        "AGE" | "LAST SCHEDULE" => {
                            if let Some(secs) = age_secs(&text) {
                                cell = cell.sort_key(secs);
                            }
                        }
                        _ => {}
                    }
                    cell
                })
                .collect();
            Row { id, cells }
        })
        .collect()
}

/// `a/b` as two numbers.
fn fraction(text: &str) -> Option<(u64, u64)> {
    let (a, b) = text.split_once('/')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// An object's health, from its row: a tone and a short word for the
/// inspector's chip. None for kinds without one.
pub fn health(kind: &str, columns: &[String], row: &[String]) -> Option<(Tone, String)> {
    let col = |name: &str| {
        columns
            .iter()
            .position(|c| c == name)
            .and_then(|ix| row.get(ix))
            .map(String::as_str)
    };
    match kind {
        "Pod" => {
            let status = col("STATUS")?;
            let ready = col("READY").and_then(fraction);
            let tone = match status {
                "Running" if ready.is_none_or(|(a, b)| a == b) => Tone::Success,
                "Running" | "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" => {
                    Tone::Accent
                }
                "Succeeded" | "Completed" => Tone::Neutral,
                s if s.starts_with("Init:") => Tone::Accent,
                _ => Tone::Danger,
            };
            Some((tone, status.to_owned()))
        }
        "Deployment" | "StatefulSet" => {
            let (ready, want) = fraction(col("READY")?)?;
            Some(match (ready, want) {
                (_, 0) => (Tone::Neutral, "scaled to zero".to_owned()),
                (r, w) if r == w => (Tone::Success, format!("{r}/{w} ready")),
                (0, w) => (Tone::Danger, format!("0/{w} ready")),
                (r, w) => (Tone::Accent, format!("{r}/{w} ready")),
            })
        }
        "Job" => {
            let (done, want) = fraction(col("COMPLETIONS")?)?;
            Some(if done >= want {
                (Tone::Success, "complete".to_owned())
            } else {
                (Tone::Accent, format!("{done}/{want} done"))
            })
        }
        "Node" => {
            let status = col("STATUS")?;
            Some(if status == "Ready" {
                (Tone::Success, "Ready".to_owned())
            } else {
                (Tone::Danger, status.to_owned())
            })
        }
        "Event" => {
            let kind = col("TYPE")?;
            Some(if kind == "Warning" {
                (Tone::Accent, "Warning".to_owned())
            } else {
                (Tone::Neutral, kind.to_owned())
            })
        }
        _ => None,
    }
}

/// A kubectl age (`45s`, `32m`, `5h`, `2d4h`, `3y`) in seconds.
pub fn age_secs(text: &str) -> Option<f64> {
    let mut total = 0f64;
    let mut number = String::new();
    let mut any = false;
    for c in text.trim().chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            's' => 1.,
            'm' => 60.,
            'h' => 3600.,
            'd' => 86_400.,
            'y' => 31_536_000.,
            _ => return None,
        };
        total += number.parse::<f64>().ok()? * unit;
        number.clear();
        any = true;
    }
    (any && number.is_empty()).then_some(total)
}

/// How many rows of an event list are warnings.
pub fn warnings(table: &TableOutput) -> usize {
    let Some(col) = table.columns.iter().position(|c| c == "TYPE") else {
        return 0;
    };
    table
        .rows
        .iter()
        .filter(|r| r.get(col).is_some_and(|t| t == "Warning"))
        .count()
}

fn text_at(object: &Value, pointer: &str) -> Option<String> {
    match object.pointer(pointer)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn num_at(object: &Value, pointer: &str) -> i64 {
    object.pointer(pointer).and_then(Value::as_i64).unwrap_or(0)
}

/// `2026-12-20T10:46:03Z` as `2026-12-20 10:46 UTC`.
pub fn timestamp(text: &str) -> String {
    match text.strip_suffix('Z').and_then(|t| t.split_once('T')) {
        Some((date, time)) if time.len() >= 5 => format!("{date} {} UTC", &time[..5]),
        _ => text.to_owned(),
    }
}

/// `{"app": "web"}` as `app=web` (sorted, comma-separated).
fn pairs(map: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = map
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
        .collect();
    out.sort();
    out
}

/// The object's labels, `key=value`.
pub fn labels(object: &Value) -> Vec<String> {
    pairs(object.pointer("/metadata/labels"))
}

/// The label selector of the pods a workload or Service runs on:
/// `app=web,tier=front`.
pub fn pod_selector(kind: &str, object: &Value) -> Option<String> {
    let map = match kind {
        "Deployment" | "StatefulSet" | "Job" => object.pointer("/spec/selector/matchLabels"),
        "Service" => object.pointer("/spec/selector"),
        _ => None,
    };
    let pairs = pairs(map);
    (!pairs.is_empty()).then(|| pairs.join(","))
}

/// The images of a pod (or a workload's pod template).
pub fn images(object: &Value) -> Vec<String> {
    let spec = object
        .pointer("/spec/template/spec")
        .or_else(|| object.get("spec"));
    spec.and_then(|s| s.get("containers"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("image").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// The inspector's facts about `object` (a `kind`): where it lives, when
/// it was made, what it runs and who owns it. Never a Secret's values.
pub fn facts(kind: &str, object: &Value) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut push = |label: &'static str, value: Option<String>| {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            out.push((label, value));
        }
    };
    push("Namespace", text_at(object, "/metadata/namespace"));
    push(
        "Created",
        text_at(object, "/metadata/creationTimestamp").map(|t| timestamp(&t)),
    );
    match kind {
        "Deployment" | "StatefulSet" => {
            let want = replicas(object);
            push(
                "Replicas",
                Some(format!(
                    "{want} wanted, {} ready, {} available",
                    num_at(object, "/status/readyReplicas"),
                    num_at(object, "/status/availableReplicas")
                )),
            );
            let strategy = object
                .pointer("/spec/strategy/type")
                .or_else(|| object.pointer("/spec/updateStrategy/type"))
                .and_then(Value::as_str)
                .map(|t| {
                    match (
                        text_at(object, "/spec/strategy/rollingUpdate/maxSurge"),
                        text_at(object, "/spec/strategy/rollingUpdate/maxUnavailable"),
                    ) {
                        (Some(surge), Some(unavailable)) => {
                            format!("{t} {surge} / {unavailable}")
                        }
                        _ => t.to_owned(),
                    }
                });
            push("Strategy", strategy);
            push("Selector", pod_selector(kind, object));
            push("Revision", revision(object));
        }
        "Pod" => {
            push("Phase", text_at(object, "/status/phase"));
            push("Node", text_at(object, "/spec/nodeName"));
            push("Pod IP", text_at(object, "/status/podIP"));
            let restarts: i64 = object
                .pointer("/status/containerStatuses")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|c| c.get("restartCount").and_then(Value::as_i64).unwrap_or(0))
                .sum();
            push("Restarts", Some(restarts.to_string()));
        }
        "Service" => {
            push("Type", text_at(object, "/spec/type"));
            push("Cluster IP", text_at(object, "/spec/clusterIP"));
            let ports: Vec<String> = object
                .pointer("/spec/ports")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|p| {
                    let port = text_at(p, "/port").unwrap_or_default();
                    match text_at(p, "/targetPort") {
                        Some(target) if target != port => format!("{port} → {target}"),
                        _ => port,
                    }
                })
                .collect();
            push("Ports", Some(ports.join(", ")));
            push("Selector", pod_selector(kind, object));
        }
        "Job" => {
            push(
                "Completions",
                Some(format!(
                    "{} of {}",
                    num_at(object, "/status/succeeded"),
                    object
                        .pointer("/spec/completions")
                        .and_then(Value::as_i64)
                        .unwrap_or(1)
                )),
            );
        }
        "ConfigMap" | "Secret" => {
            push("Type", text_at(object, "/type"));
            let mut keys: Vec<String> = ["/data", "/binaryData"]
                .iter()
                .filter_map(|p| object.pointer(p).and_then(Value::as_object))
                .flat_map(|m| m.keys().cloned())
                .collect();
            keys.sort();
            push("Keys", Some(keys.join(", ")));
        }
        "Ingress" => {
            let hosts: Vec<String> = object
                .pointer("/spec/rules")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|r| text_at(r, "/host"))
                .collect();
            push("Hosts", Some(hosts.join(", ")));
            push("Class", text_at(object, "/spec/ingressClassName"));
        }
        "Node" => {
            push(
                "Kubelet",
                text_at(object, "/status/nodeInfo/kubeletVersion"),
            );
            push("OS", text_at(object, "/status/nodeInfo/osImage"));
            let internal = object
                .pointer("/status/addresses")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|a| a.get("type").and_then(Value::as_str) == Some("InternalIP"))
                .and_then(|a| text_at(a, "/address"));
            push("Address", internal);
        }
        _ => {}
    }
    let images = images(object);
    if !images.is_empty() {
        push(
            if images.len() == 1 { "Image" } else { "Images" },
            Some(images.join(", ")),
        );
    }
    let owner = object.pointer("/metadata/ownerReferences/0").and_then(|o| {
        Some(format!(
            "{}/{}",
            o.get("kind")?.as_str()?.to_ascii_lowercase(),
            o.get("name")?.as_str()?
        ))
    });
    push("Owner", owner);
    out
}

/// A namespace as chosen: blank (or only spaces) means every namespace,
/// so no label ever prints an empty one.
pub fn chosen_namespace(namespace: Option<String>) -> Option<String> {
    namespace
        .map(|ns| ns.trim().to_owned())
        .filter(|ns| !ns.is_empty())
}

/// The status bar's place: `kind-dev · shop`, `kind-dev · all namespaces`,
/// `no context`.
pub fn place_label(context: Option<&str>, namespace: Option<&str>) -> String {
    let namespace = namespace.map(str::trim).filter(|ns| !ns.is_empty());
    match (context.map(str::trim).filter(|c| !c.is_empty()), namespace) {
        (Some(c), Some(ns)) => format!("{c} · {ns}"),
        (Some(c), None) => format!("{c} · all namespaces"),
        (None, _) => "no context".to_owned(),
    }
}

/// Where Apply puts objects that name no namespace: the namespace shown,
/// else (every namespace shown) the context's own, else `default`; and
/// whether that is a fallback (the window shows every namespace, and Apply
/// needs one).
pub fn apply_namespace(namespace: Option<&str>, context_default: Option<&str>) -> (String, bool) {
    let pick = |ns: Option<&str>| {
        ns.map(str::trim)
            .filter(|ns| !ns.is_empty())
            .map(str::to_owned)
    };
    match pick(namespace) {
        Some(ns) => (ns, false),
        None => (
            pick(context_default).unwrap_or_else(|| "default".to_owned()),
            true,
        ),
    }
}

/// An object picked in the table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picked {
    pub kind: &'static Kind,
    pub name: String,
    /// Its namespace (none for cluster-scoped kinds).
    pub namespace: Option<String>,
}

impl Picked {
    /// `deployment/api`.
    pub fn label(&self) -> String {
        format!("{}/{}", self.kind.kind.to_ascii_lowercase(), self.name)
    }

    /// `deployment/api in kind-dev/default`.
    pub fn place(&self, context: &str) -> String {
        match &self.namespace {
            Some(ns) => format!("{} in {context}/{ns}", self.label()),
            None => format!("{} in {context}", self.label()),
        }
    }
}

/// The object on `row` of `table` (listed as `kind`): its NAME column and
/// its NAMESPACE column (every namespace listed) or the table's namespace.
pub fn picked(table: &TableOutput, kind: &'static Kind, row: usize) -> Option<Picked> {
    let cells = table.rows.get(row)?;
    let col = |name: &str| table.columns.iter().position(|c| c == name);
    let name = cells.get(col("NAME")?)?.clone();
    let namespace = match col("NAMESPACE") {
        Some(ix) => cells.get(ix).cloned(),
        None => table.namespace.clone(),
    }
    .filter(|_| kind.namespaced);
    Some(Picked {
        kind,
        name,
        namespace,
    })
}

/// What can be done to an object of a kind, beyond reading it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verbs {
    pub logs: bool,
    pub exec: bool,
    pub forward: bool,
    pub scale: bool,
    pub restart: bool,
    pub undo: bool,
    pub reveal: bool,
    pub delete: bool,
}

pub fn verbs(kind: &str) -> Verbs {
    let workload = matches!(kind, "Deployment" | "StatefulSet");
    Verbs {
        logs: matches!(kind, "Pod" | "Deployment" | "StatefulSet" | "Job"),
        exec: matches!(kind, "Pod") || workload,
        forward: matches!(kind, "Pod" | "Service") || workload,
        scale: workload,
        restart: workload,
        undo: kind == "Deployment",
        reveal: kind == "Secret",
        delete: !matches!(kind, "Event" | "Node"),
    }
}

/// What `log.read`, `pod.exec` and `port.forward` take for an object: a
/// pod's name, else `kind/name`.
pub fn pod_target(picked: &Picked) -> String {
    if picked.kind.kind == "Pod" {
        picked.name.clone()
    } else {
        picked.label()
    }
}

/// A Deployment's or StatefulSet's `spec.replicas` (1 when unset).
pub fn replicas(object: &Value) -> i64 {
    object
        .pointer("/spec/replicas")
        .and_then(Value::as_i64)
        .unwrap_or(1)
}

/// A Deployment's current revision.
pub fn revision(object: &Value) -> Option<String> {
    object
        .pointer("/metadata/annotations/deployment.kubernetes.io~1revision")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// The containers of a pod (or of a workload's pod template).
pub fn containers(object: &Value) -> Vec<String> {
    let spec = object
        .pointer("/spec/template/spec")
        .or_else(|| object.get("spec"));
    spec.and_then(|s| s.get("containers"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// The scale confirmation's summary: `replicas 3 → 5`.
pub fn scale_summary(from: i64, to: u32) -> String {
    format!("replicas {from} → {to}")
}

/// Whether deleting needs the object's name typed: on a prod context.
pub fn typed_delete(context: Option<&ContextRow>) -> bool {
    // An unknown context is treated as prod.
    context.is_none_or(|c| c.prod)
}

/// A command line as `pod.exec`'s `command`: words split on whitespace,
/// with '…' and "…" quoting (no escapes, no shell: for a pipeline, run
/// `sh -c '…'`).
pub fn split_command(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                in_word = true;
            }
            None if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            None => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if let Some(q) = quote {
        return Err(format!("unclosed {q} quote"));
    }
    if in_word {
        words.push(word);
    }
    if words.is_empty() {
        return Err("type a command".to_owned());
    }
    Ok(words)
}

/// A port as the forward dialog takes it: a number, or blank / `auto` for
/// the object's first.
pub fn parse_port(text: &str) -> Result<Option<u16>, String> {
    let text = text.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    text.parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .map(Some)
        .ok_or_else(|| format!("{text:?} is not a port"))
}

/// `3 lines`, `1 line`.
pub fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn row(name: &str, prod: bool, tags: &[&str]) -> ContextRow {
        ContextRow {
            name: name.into(),
            cluster: name.into(),
            server: "https://k8s.example.com/".into(),
            user: "me".into(),
            namespace: None,
            current: false,
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            prod,
            prod_reason: None,
            stale: false,
            protected_namespaces: Vec::new(),
            reachable: None,
            version: None,
        }
    }

    #[test]
    fn badges_tell_tagged_from_guessed_prod() {
        assert_eq!(Badge::of(&row("dev", false, &[])), Badge::None);
        assert_eq!(Badge::of(&row("shop", true, &["prod"])), Badge::Prod);
        assert_eq!(
            Badge::of(&row("eks-production", true, &[])),
            Badge::LooksProd
        );
        assert_eq!(Badge::Prod.label(), Some("PROD"));
        assert_eq!(
            server_label(&row("x", false, &[])),
            "https://k8s.example.com"
        );
        assert!(typed_delete(None));
        assert!(typed_delete(Some(&row("shop", true, &["prod"]))));
        assert!(!typed_delete(Some(&row("dev", false, &[]))));
    }

    #[test]
    fn rows_pick_objects() {
        let table = TableOutput {
            context: "dev".into(),
            kind: "Pod".into(),
            namespace: None,
            columns: vec!["NAMESPACE".into(), "NAME".into(), "READY".into()],
            rows: vec![vec!["web".into(), "api-1".into(), "1/1".into()]],
            truncated: false,
        };
        let pods = &KINDS[0];
        let picked = picked(&table, pods, 0).unwrap_or_else(|| panic!("no row"));
        assert_eq!(
            picked,
            Picked {
                kind: pods,
                name: "api-1".into(),
                namespace: Some("web".into())
            }
        );
        assert_eq!(picked.place("dev"), "pod/api-1 in dev/web");
        assert_eq!(pod_target(&picked), "api-1");
        assert_eq!(super::picked(&table, pods, 3), None);
        assert_eq!(rows_of(&table, pods)[0].id, "web/api-1");
        let nodes = KINDS
            .iter()
            .find(|k| k.kind == "Node")
            .unwrap_or_else(|| panic!("no nodes"));
        let node = super::picked(&table, nodes, 0).unwrap_or_else(|| panic!("no row"));
        assert_eq!(node.namespace, None);
    }

    #[test]
    fn verbs_follow_the_kind() {
        let d = verbs("Deployment");
        assert!(d.scale && d.restart && d.undo && d.logs && d.exec && d.forward && d.delete);
        assert!(!d.reveal);
        let s = verbs("Secret");
        assert!(s.reveal && s.delete && !s.scale && !s.logs);
        assert!(!verbs("Event").delete);
        assert!(verbs("StatefulSet").scale && !verbs("StatefulSet").undo);
    }

    #[test]
    fn objects_answer_replicas_revisions_and_containers() {
        let deploy = json!({
            "metadata": { "annotations": { "deployment.kubernetes.io/revision": "2" } },
            "spec": { "replicas": 3, "template": { "spec": { "containers": [{ "name": "api" }, { "name": "proxy" }] } } },
        });
        assert_eq!(replicas(&deploy), 3);
        assert_eq!(revision(&deploy).as_deref(), Some("2"));
        assert_eq!(containers(&deploy), ["api", "proxy"]);
        let pod = json!({ "spec": { "containers": [{ "name": "web" }] } });
        assert_eq!(containers(&pod), ["web"]);
        assert_eq!(replicas(&pod), 1);
        assert_eq!(scale_summary(3, 0), "replicas 3 → 0");
    }

    #[test]
    fn commands_split_with_quotes() {
        assert_eq!(
            split_command("ls -la /app").unwrap_or_default(),
            ["ls", "-la", "/app"]
        );
        assert_eq!(
            split_command(r#"sh -c 'ps aux | grep "node x"'"#).unwrap_or_default(),
            ["sh", "-c", r#"ps aux | grep "node x""#]
        );
        assert_eq!(split_command("echo ''").unwrap_or_default(), ["echo", ""]);
        assert!(split_command("echo 'x").is_err());
        assert!(split_command("   ").is_err());
        assert_eq!(parse_port(" 8080 "), Ok(Some(8080)));
        assert_eq!(parse_port("auto"), Ok(None));
        assert!(parse_port("http").is_err());
        assert_eq!(plural(1, "line"), "1 line");
        assert_eq!(plural(2, "line"), "2 lines");
    }

    #[test]
    fn health_ages_and_columns() {
        let cols = |c: &[&str]| c.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let row = |c: &[&str]| c.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let pod = cols(&["NAME", "READY", "STATUS"]);
        assert_eq!(
            health("Pod", &pod, &row(&["a", "1/1", "Running"])),
            Some((Tone::Success, "Running".into()))
        );
        assert_eq!(
            health("Pod", &pod, &row(&["a", "0/1", "Running"])).map(|h| h.0),
            Some(Tone::Accent)
        );
        assert_eq!(
            health("Pod", &pod, &row(&["a", "0/1", "CrashLoopBackOff"])).map(|h| h.0),
            Some(Tone::Danger)
        );
        let deploy = cols(&["NAME", "READY"]);
        assert_eq!(
            health("Deployment", &deploy, &row(&["a", "2/2"])),
            Some((Tone::Success, "2/2 ready".into()))
        );
        assert_eq!(
            health("Deployment", &deploy, &row(&["a", "0/0"])).map(|h| h.0),
            Some(Tone::Neutral)
        );
        assert_eq!(health("ConfigMap", &deploy, &row(&["a", "1"])), None);
        assert_eq!(age_secs("32m"), Some(1920.));
        assert_eq!(age_secs("2d4h"), Some(187_200.));
        assert_eq!(age_secs("<unknown>"), None);
        assert_eq!(age_secs("12"), None);
        assert_eq!(timestamp("2026-12-20T10:46:03Z"), "2026-12-20 10:46 UTC");

        let events = TableOutput {
            context: "dev".into(),
            kind: "Event".into(),
            namespace: Some("web".into()),
            columns: cols(&["NAME", "TYPE", "REASON", "OBJECT", "MESSAGE", "AGE"]),
            rows: vec![
                row(&["x.1", "Warning", "BackOff", "pod/a", "back-off", "2m"]),
                row(&["x.2", "Normal", "Pulled", "pod/a", "pulled", "5m"]),
            ],
            truncated: false,
        };
        let titles: Vec<String> = columns_of(&events)
            .iter()
            .map(|c| c.title().to_string())
            .collect();
        assert_eq!(titles, ["Type", "Reason", "Object", "Message", "Age"]);
        assert_eq!(warnings(&events), 1);
        let kind = KINDS
            .iter()
            .find(|k| k.kind == "Event")
            .unwrap_or(&KINDS[0]);
        let rows = rows_of(&events, kind);
        assert_eq!(rows[0].id, "web/x.1");
        assert_eq!(rows[0].cells.len(), 5);
    }

    #[test]
    fn labels_never_print_an_empty_namespace() {
        assert_eq!(chosen_namespace(Some(String::new())), None);
        assert_eq!(
            chosen_namespace(Some(" shop ".into())).as_deref(),
            Some("shop")
        );
        assert_eq!(place_label(Some("dev"), Some("shop")), "dev · shop");
        assert_eq!(place_label(Some("dev"), None), "dev · all namespaces");
        assert_eq!(place_label(Some("dev"), Some("")), "dev · all namespaces");
        assert_eq!(place_label(None, Some("shop")), "no context");
        // All namespaces: Apply names the one it will use.
        assert_eq!(
            apply_namespace(None, Some("team-a")),
            ("team-a".into(), true)
        );
        assert_eq!(apply_namespace(None, None), ("default".into(), true));
        assert_eq!(
            apply_namespace(Some(""), Some(" ")),
            ("default".into(), true)
        );
        assert_eq!(
            apply_namespace(Some("shop"), Some("team-a")),
            ("shop".into(), false)
        );
    }

    #[test]
    fn facts_say_what_an_object_is() {
        let deploy = json!({
            "metadata": { "namespace": "shop", "creationTimestamp": "2026-12-20T10:46:00Z",
                "labels": { "tier": "front", "app": "web" },
                "annotations": { "deployment.kubernetes.io/revision": "3" } },
            "spec": { "replicas": 2, "selector": { "matchLabels": { "app": "web" } },
                "strategy": { "type": "RollingUpdate", "rollingUpdate": { "maxSurge": "25%", "maxUnavailable": "25%" } },
                "template": { "spec": { "containers": [{ "name": "web", "image": "nginx:alpine" }] } } },
            "status": { "readyReplicas": 2, "availableReplicas": 2 },
        });
        let facts = facts("Deployment", &deploy);
        let get = |label: &str| {
            facts
                .iter()
                .find(|(l, _)| *l == label)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("Namespace").as_deref(), Some("shop"));
        assert_eq!(get("Created").as_deref(), Some("2026-12-20 10:46 UTC"));
        assert_eq!(
            get("Replicas").as_deref(),
            Some("2 wanted, 2 ready, 2 available")
        );
        assert_eq!(get("Strategy").as_deref(), Some("RollingUpdate 25% / 25%"));
        assert_eq!(get("Image").as_deref(), Some("nginx:alpine"));
        assert_eq!(labels(&deploy), ["app=web", "tier=front"]);
        assert_eq!(
            pod_selector("Deployment", &deploy).as_deref(),
            Some("app=web")
        );
        let secret = json!({ "type": "Opaque", "data": { "password": "••••" } });
        let facts = super::facts("Secret", &secret);
        assert!(
            facts.contains(&("Keys", "password".to_owned())),
            "{facts:?}"
        );
        assert!(!format!("{facts:?}").contains('•'));
    }
}
