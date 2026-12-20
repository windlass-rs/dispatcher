//! [`CapstanRule`]: one `[[rule]]` of Capstan's policy files, and its
//! conditions over a [`KubeTarget`].

use std::sync::Arc;

use windlass_core::policy::{
    Condition, OneOrMany, Rule, RuleError, RuleHead, Subject, wildcard_matches,
};

use super::{KubeTarget, Verb};

windlass_core::policy_rule! {
    /// One `[[rule]]`. Every condition is optional; a rule matches when all
    /// of its conditions do, and the first matching rule decides.
    pub struct CapstanRule {
        /// Context names, with `*` wildcards (`eks-*`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub context: Option<OneOrMany>,
        /// Context tags from capstan.toml, case-insensitive: any of them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tags: Option<OneOrMany>,
        /// Whether the context is prod: tagged `prod`/`production`, or
        /// untagged with `prod` in its name or server URL.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub prod: Option<bool>,
        /// Namespaces, with `*` wildcards: any namespace the call touches.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub namespace: Option<OneOrMany>,
        /// Whether the call touches a protected namespace (kube-system,
        /// kube-public, kube-node-lease and capstan.toml's).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub protected: Option<bool>,
        /// Kinds (`Deployment`, `Secret`), case-insensitive: any the call
        /// touches.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub kind: Option<OneOrMany>,
        /// Verbs: `contexts`, `list`, `get`, `logs`, `events`, `diff`,
        /// `apply`, `delete`, `scale`, `restart`, `undo`, `reveal`, `tag`,
        /// `exec`, `forward`, `stop`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verb: Option<OneOrMany>,
        /// Whether the call is a dry run (`resource.apply` with `dry_run`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dry_run: Option<bool>,
        /// Whether the call touches more than one object through a label
        /// selector (`resource.delete`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bulk: Option<bool>,
        /// `false`: the context isn't in the kubeconfig.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub known: Option<bool>,
        /// `port.stop`: whether every forward it stops was started by the
        /// same caller.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub own: Option<bool>,
    }
}

fn entries(list: &OneOrMany, key: &str) -> Result<Vec<String>, RuleError> {
    let items = list.list();
    if items.is_empty() {
        return Err(RuleError::Condition(format!(
            "an empty {key} list matches nothing; leave the key out to match any"
        )));
    }
    items
        .into_iter()
        .map(|s| {
            let s = s.trim();
            if s.is_empty() {
                Err(RuleError::Condition(format!(
                    "invalid {key}: entries can't be empty"
                )))
            } else {
                Ok(s.to_owned())
            }
        })
        .collect()
}

impl Rule for CapstanRule {
    type Target = KubeTarget;
    const USER_CLIENTS_REASON: &'static str = "your own `capstan` commands act for you";
    const LIST_HINT: &'static str = " (`capstan policy rules` shows the ids)";

    fn conditions(&self) -> Result<Vec<Arc<dyn Condition<KubeTarget>>>, RuleError> {
        let mut out: Vec<Arc<dyn Condition<KubeTarget>>> = Vec::new();
        if let Some(known) = self.known {
            out.push(Arc::new(Flag::new("known", known, |t| t.known)));
        }
        if let Some(list) = &self.context {
            out.push(Arc::new(Contexts(entries(list, "context")?)));
        }
        if let Some(list) = &self.tags {
            out.push(Arc::new(Tags(entries(list, "tags")?)));
        }
        if let Some(prod) = self.prod {
            out.push(Arc::new(Flag::new("prod", prod, |t| t.prod)));
        }
        if let Some(list) = &self.namespace {
            out.push(Arc::new(Namespaces(entries(list, "namespace")?)));
        }
        if let Some(protected) = self.protected {
            out.push(Arc::new(Flag::new("protected", protected, |t| t.protected)));
        }
        if let Some(list) = &self.kind {
            out.push(Arc::new(Kinds(entries(list, "kind")?)));
        }
        if let Some(list) = &self.verb {
            let verbs = entries(list, "verb")?
                .iter()
                .map(|v| {
                    Verb::parse(v).ok_or_else(|| {
                        RuleError::Condition(format!(
                            "invalid verb {v:?}: expected one of {}",
                            Verb::ALL
                                .iter()
                                .map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            out.push(Arc::new(Verbs(verbs)));
        }
        if let Some(dry_run) = self.dry_run {
            out.push(Arc::new(Flag::new("dry_run", dry_run, |t| t.dry_run)));
        }
        if let Some(bulk) = self.bulk {
            out.push(Arc::new(Flag::new("bulk", bulk, |t| t.bulk)));
        }
        if let Some(own) = self.own {
            out.push(Arc::new(Flag::new("own", own, |t| t.own)));
        }
        Ok(out)
    }

    fn id_subject(&self) -> Option<String> {
        [&self.context, &self.tags, &self.namespace, &self.verb]
            .into_iter()
            .flatten()
            .find_map(|l| l.list().first().map(|s| (*s).to_owned()))
    }
}

type KubeSubject<'a> = Subject<'a, KubeTarget>;

fn target<'a>(s: &KubeSubject<'a>) -> Result<&'a KubeTarget, String> {
    s.target
        .ok_or_else(|| format!("{} names no context", s.action))
}

/// A boolean condition (`prod = true`).
struct Flag {
    key: &'static str,
    want: bool,
    get: fn(&KubeTarget) -> bool,
}

impl Flag {
    fn new(key: &'static str, want: bool, get: fn(&KubeTarget) -> bool) -> Self {
        Self { key, want, get }
    }
}

impl std::fmt::Debug for Flag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} = {}", self.key, self.want)
    }
}

impl Condition<KubeTarget> for Flag {
    fn check(&self, s: &KubeSubject<'_>, _: &RuleHead<'_>) -> Result<(), String> {
        let have = (self.get)(target(s)?);
        if have == self.want {
            Ok(())
        } else {
            Err(format!("{} is {have}", self.key))
        }
    }

    fn describe(&self) -> String {
        if self.want {
            self.key.replace('_', " ")
        } else {
            format!("not {}", self.key.replace('_', " "))
        }
    }
}

/// `context = ...`.
#[derive(Debug)]
struct Contexts(Vec<String>);

impl Condition<KubeTarget> for Contexts {
    fn check(&self, s: &KubeSubject<'_>, _: &RuleHead<'_>) -> Result<(), String> {
        let t = target(s)?;
        if self.0.iter().any(|p| wildcard_matches(p, &t.context)) {
            Ok(())
        } else {
            Err(format!(
                "context {} is not {}",
                t.context,
                self.0.join(", ")
            ))
        }
    }

    fn describe(&self) -> String {
        format!("context {}", self.0.join(", "))
    }
}

/// `tags = ...`.
#[derive(Debug)]
struct Tags(Vec<String>);

impl Condition<KubeTarget> for Tags {
    fn check(&self, s: &KubeSubject<'_>, _: &RuleHead<'_>) -> Result<(), String> {
        let t = target(s)?;
        if t.tags
            .iter()
            .any(|have| self.0.iter().any(|want| have.eq_ignore_ascii_case(want)))
        {
            Ok(())
        } else {
            Err(format!(
                "context {} is not tagged {}",
                t.context,
                self.0.join(", ")
            ))
        }
    }

    fn describe(&self) -> String {
        format!("tagged {}", self.0.join(", "))
    }
}

/// `namespace = ...`: any namespace the call touches.
#[derive(Debug)]
struct Namespaces(Vec<String>);

impl Condition<KubeTarget> for Namespaces {
    fn check(&self, s: &KubeSubject<'_>, _: &RuleHead<'_>) -> Result<(), String> {
        let t = target(s)?;
        if t.namespaces
            .iter()
            .any(|ns| self.0.iter().any(|p| wildcard_matches(p, ns)))
        {
            Ok(())
        } else if t.namespaces.is_empty() {
            Err("the call touches no namespace".to_owned())
        } else {
            Err(format!(
                "namespace {} is not {}",
                t.namespaces.join(", "),
                self.0.join(", ")
            ))
        }
    }

    fn describe(&self) -> String {
        format!("namespace {}", self.0.join(", "))
    }
}

/// `kind = ...`: any kind the call touches.
#[derive(Debug)]
struct Kinds(Vec<String>);

impl Condition<KubeTarget> for Kinds {
    fn check(&self, s: &KubeSubject<'_>, _: &RuleHead<'_>) -> Result<(), String> {
        let t = target(s)?;
        if t.kinds
            .iter()
            .any(|k| self.0.iter().any(|want| k.eq_ignore_ascii_case(want)))
        {
            Ok(())
        } else if t.kinds.is_empty() {
            Err("the call names no kind".to_owned())
        } else {
            Err(format!(
                "kind {} is not {}",
                t.kinds.join(", "),
                self.0.join(", ")
            ))
        }
    }

    fn describe(&self) -> String {
        format!("kind {}", self.0.join(", "))
    }
}

/// `verb = ...`.
#[derive(Debug)]
struct Verbs(Vec<Verb>);

impl Condition<KubeTarget> for Verbs {
    fn check(&self, s: &KubeSubject<'_>, _: &RuleHead<'_>) -> Result<(), String> {
        let t = target(s)?;
        if self.0.contains(&t.verb) {
            Ok(())
        } else {
            Err(format!(
                "verb {} is not {}",
                t.verb.as_str(),
                self.0
                    .iter()
                    .map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    }

    fn describe(&self) -> String {
        format!(
            "verb {}",
            self.0
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}
