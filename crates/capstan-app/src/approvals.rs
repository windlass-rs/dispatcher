//! Capstan's words on the shell's approval cards: the cluster target
//! (context, prod highlighted, namespace, object, verb, the change) under
//! the policy's summary, and for `resource.apply` the masked diff. This is
//! how a user approves an agent's change to a cluster.

use std::rc::Rc;

use capstan_core::policy::KubeTarget;
use windlass_core::action::PendingApproval;
use windlass_ui::approvals::{ApprovalDetail, ApprovalPresenter, ApprovalStack};

use crate::api::Api;

pub struct CapstanPresenter;

impl ApprovalPresenter for CapstanPresenter {
    fn details(&self, approval: &PendingApproval) -> Vec<ApprovalDetail> {
        target(approval).map(|t| details(&t)).unwrap_or_default()
    }

    fn diff(&self, approval: &PendingApproval) -> Option<String> {
        target(approval)?.detail
    }
}

/// The approval's cluster target, if the policy resolved one.
pub fn target(approval: &PendingApproval) -> Option<KubeTarget> {
    approval
        .context
        .as_ref()?
        .target
        .as_ref()?
        .parse::<KubeTarget>()
}

/// The card's lines for `target`.
pub fn details(target: &KubeTarget) -> Vec<ApprovalDetail> {
    let mut out = Vec::new();
    let mut context = target.context.clone();
    if let Some(cluster) = &target.cluster {
        context = format!("{context} · {cluster}");
    }
    if target.prod {
        context = format!("{context} · PROD");
    }
    let context = ApprovalDetail::new("Context", context);
    out.push(if target.prod {
        context.emphasized()
    } else {
        context
    });
    if let Some(reason) = target.prod_reason.as_ref().filter(|_| target.prod) {
        out.push(ApprovalDetail::new("Prod", reason.clone()).emphasized());
    }
    if let Some(user) = &target.user {
        out.push(ApprovalDetail::new("Acting as", user.clone()));
    }
    if !target.namespaces.is_empty() {
        let namespaces = ApprovalDetail::new(
            "Namespace",
            if target.protected {
                format!("{} (protected)", target.namespaces.join(", "))
            } else {
                target.namespaces.join(", ")
            },
        );
        out.push(if target.protected {
            namespaces.emphasized()
        } else {
            namespaces
        });
    }
    let object = match (&target.object, target.count) {
        (Some(object), Some(n)) if target.bulk => Some(format!("{object} ({n} objects)")),
        (Some(object), _) => Some(object.clone()),
        (None, _) if !target.kinds.is_empty() => Some(target.kinds.join(", ")),
        (None, _) => None,
    };
    if let Some(object) = object {
        out.push(ApprovalDetail::new("Object", object));
    }
    let verb = ApprovalDetail::new(
        "Verb",
        if target.dry_run {
            format!("{} (dry run)", target.verb.as_str())
        } else {
            target.verb.as_str().to_owned()
        },
    );
    out.push(if target.dry_run {
        verb
    } else {
        verb.emphasized()
    });
    if let Some(change) = &target.change {
        out.push(ApprovalDetail::new("Change", change.clone()));
    }
    out
}

/// The approval stack of a window using `api`.
pub fn stack(api: Api) -> ApprovalStack {
    ApprovalStack::new(Rc::new(api), Rc::new(CapstanPresenter))
}
