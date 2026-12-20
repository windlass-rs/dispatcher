//! What `capstan mcp` (and the daemon's MCP HTTP endpoint) serves: tool
//! groups, hidden actions and instructions for `windlass-mcp`.

use std::sync::Arc;

use capstan_core::{CAPSTAN, Capstan};
use windlass_core::Product;
use windlass_mcp::{GroupSet, HiddenActions, McpProduct, Text, ToolCatalog, ToolGroupDef};

pub const INSTRUCTIONS: &str = "Capstan is the user's Kubernetes console. Every tool names its \
kubeconfig context: list them with context.list (prod contexts are marked). Reads are free: \
resource.list (compact tables), resource.get (Secret values are always masked), log.read (asks \
first on prod). Before changing anything, call resource.apply with dry_run: true and show the \
diff; a real resource.apply waits for the user's approval in `capstan approvals watch`, and on \
prod it asks every time. port.forward returns a local URL (127.0.0.1) to a pod or Service and \
runs until port.stop; asking again for the same target returns the running one. Agents never \
delete or exec on prod, never change, exec or forward in protected namespaces (kube-system...) \
and never see Secret values. More tools (pod.exec, resource.delete, workload.scale, \
workload.restart, rollout.undo, resource.diff, event.list, port.list): `capstan mcp --tools \
core,ops`.";

/// The core group: what an agent needs to look, to change safely, and to
/// reach a service.
pub const CORE: [&str; 7] = [
    "context.list",
    "resource.list",
    "resource.get",
    "log.read",
    // With `dry_run: true`, the diff (what `resource.diff` does).
    "resource.apply",
    "port.forward",
    "port.stop",
];

/// `--tools ops`: the other changes, commands in pods, and the rest.
pub const OPS: [&str; 8] = [
    "pod.exec",
    "resource.delete",
    "workload.scale",
    "workload.restart",
    "rollout.undo",
    "resource.diff",
    "event.list",
    "port.list",
];

pub fn product() -> Arc<McpProduct> {
    let mut hidden = HiddenActions::default();
    // The user's alone: Secret values, tags, and the rules themselves.
    hidden.ids.push("resource.reveal".into());
    hidden.ids.push("context.tag".into());
    hidden.prefixes.push("policy.".into());
    Arc::new(McpProduct {
        identity: CAPSTAN,
        instructions: INSTRUCTIONS.into(),
        tools: ToolCatalog {
            groups: vec![
                ToolGroupDef::new("core").ids(CORE),
                ToolGroupDef::new("ops").ids(OPS),
            ],
            fallback: 1,
            default: GroupSet::of(0),
            example: "core,ops".into(),
            hidden,
            hidden_arguments: Vec::<(Text, Text)>::new(),
            shape_by_reference: Vec::new(),
        },
        approval_hint: Capstan::APPROVAL_HINT.into(),
    })
}
