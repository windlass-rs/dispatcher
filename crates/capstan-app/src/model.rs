//! What the window shows, as plain data: the kinds it browses, a context's
//! badge, a table as a grid, which verbs a kind has, the confirm texts and
//! the exec command line. Pure functions, tested here; the views draw them.

use capstan_core::actions::{ContextRow, TableOutput};
use serde_json::Value;
use windlass_ui::grid::{GridColumn, GridData};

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
    kind("Services", "services", "Service"),
    kind("ConfigMaps", "configmaps", "ConfigMap"),
    kind("Secrets", "secrets", "Secret"),
    kind("Ingresses", "ingresses", "Ingress"),
    kind("Jobs", "jobs", "Job"),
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

/// The table as the grid's data: its columns and string cells.
pub fn grid_of(table: &TableOutput) -> GridData {
    GridData::new(
        table
            .columns
            .iter()
            .map(|c| GridColumn::new(c.clone(), None))
            .collect(),
        table
            .rows
            .iter()
            .map(|row| row.iter().map(|c| Value::String(c.clone())).collect())
            .collect(),
    )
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
        assert_eq!(grid_of(&table).rows[0][1], json!("api-1"));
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
}
