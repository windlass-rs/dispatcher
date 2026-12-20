//! Quarry's words on the shell's approval cards: the database target
//! (connection, statement kind, tags, dangerous functions, the SQL) under
//! the policy's summary. This is how a user approves an agent's write.

use std::rc::Rc;

use quarry_core::DbTarget;
use windlass_core::action::PendingApproval;
use windlass_ui::approvals::{ApprovalDetail, ApprovalPresenter, ApprovalStack};

use crate::api::Api;

/// Longest SQL a card shows; "Show input" has it whole.
const SQL_CHARS: usize = 240;

pub struct QuarryPresenter;

impl ApprovalPresenter for QuarryPresenter {
    fn details(&self, approval: &PendingApproval) -> Vec<ApprovalDetail> {
        target(approval).map(|t| details(&t)).unwrap_or_default()
    }
}

/// The approval's database target, if the policy resolved one.
pub fn target(approval: &PendingApproval) -> Option<DbTarget> {
    let target = approval.context.as_ref()?.target.as_ref()?;
    target
        .parse::<DbTarget>()
        .or_else(|| serde_json::from_value(target.to_json()).ok())
}

/// The card's lines for `target`.
pub fn details(target: &DbTarget) -> Vec<ApprovalDetail> {
    let mut out = Vec::new();
    let connection = ApprovalDetail::new(
        "Connection",
        if target.prod {
            format!("{} (prod)", target.connection)
        } else {
            target.connection.clone()
        },
    );
    out.push(if target.prod {
        connection.emphasized()
    } else {
        connection
    });
    if target.sql.is_some() {
        let kind = ApprovalDetail::new(
            "Kind",
            match target.statements {
                0 | 1 => target.kind.as_str().to_owned(),
                n => format!("{} · {n} statements", target.kind.as_str()),
            },
        );
        out.push(if target.kind.is_read() {
            kind
        } else {
            kind.emphasized()
        });
    }
    if !target.tags.is_empty() {
        out.push(ApprovalDetail::new("Tags", target.tags.join(", ")));
    }
    if !target.functions.is_empty() {
        out.push(ApprovalDetail::new("Functions", target.functions.join(", ")).emphasized());
    }
    if let Some(sql) = &target.sql {
        let mut text: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.chars().count() > SQL_CHARS {
            text = text.chars().take(SQL_CHARS).collect::<String>() + "…";
        }
        out.push(ApprovalDetail::new("Statement", text));
    }
    out
}

/// The approval stack of a window using `api`.
pub fn stack(api: Api) -> ApprovalStack {
    ApprovalStack::new(Rc::new(api), Rc::new(QuarryPresenter))
}

#[cfg(test)]
mod tests {
    use quarry_core::StatementKind;

    use super::*;

    #[test]
    fn details_name_the_connection_kind_and_sql() {
        let target = DbTarget {
            connection: "live".into(),
            tags: vec!["prod".into()],
            prod: true,
            kind: StatementKind::Unknown,
            statements: 1,
            functions: vec!["setval".into()],
            sql: Some("SELECT setval('s',\n 1)".into()),
            sql_sha256: None,
        };
        let lines: Vec<(String, String, bool)> = details(&target)
            .into_iter()
            .map(|d| (d.label, d.value, d.emphasis))
            .collect();
        assert_eq!(
            lines,
            [
                ("Connection".into(), "live (prod)".into(), true),
                ("Kind".into(), "unknown".into(), true),
                ("Tags".into(), "prod".into(), false),
                ("Functions".into(), "setval".into(), true),
                ("Statement".into(), "SELECT setval('s', 1)".into(), false),
            ]
        );
    }
}
