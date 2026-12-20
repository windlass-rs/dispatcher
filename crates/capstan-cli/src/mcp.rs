//! What `capstan mcp` (and the daemon's MCP HTTP endpoint) serves: tool
//! groups, hidden actions and instructions for `windlass-mcp`.

use std::sync::Arc;

use capstan_core::{CAPSTAN, Capstan};
use windlass_core::Product;
use windlass_mcp::{GroupSet, HiddenActions, McpProduct, Text, ToolCatalog, ToolGroupDef};

pub const INSTRUCTIONS: &str = "Capstan is the user's Kubernetes console. Every tool names its \
kubeconfig context: list them with context.list (prod contexts are marked). Reads are free: \
resource.list (compact tables), resource.get (Secret values are always masked), log.read (asks \
first on prod). Before changing anything, call resource.apply with dry_run: true (or \
resource.diff) and show the diff; a real resource.apply waits for the user's approval in \
`capstan approvals watch`, and on prod it asks every time. Agents never delete on prod, never \
change protected namespaces (kube-system...) and never see Secret values. More tools \
(resource.delete, workload.scale, workload.restart, rollout.undo, event.list): `capstan mcp \
--tools core,ops`.";

/// The core group: what an agent needs to look and to change, safely.
pub const CORE: [&str; 6] = [
    "context.list",
    "resource.list",
    "resource.get",
    "log.read",
    "resource.apply",
    // In place of `port.forward` until wave 2.
    "resource.diff",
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
                ToolGroupDef::new("ops").ids([
                    "resource.delete",
                    "workload.scale",
                    "workload.restart",
                    "rollout.undo",
                    "event.list",
                ]),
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
