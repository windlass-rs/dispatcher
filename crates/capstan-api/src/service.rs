//! [`ServiceRef`]: a cluster service as another app's file names it, and its
//! identity.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The scheme of a service identity: `capstan://`.
pub const SCHEME: &str = "capstan://";

/// The kinds a forward can target, with what Capstan accepts for each
/// (`capstan-core`'s built-in kinds: name, plural and short names). The
/// first is the canonical spelling.
const KINDS: &[&[&str]] = &[
    &["pod", "pods", "po"],
    &["service", "services", "svc"],
    &["deployment", "deployments", "deploy"],
    &["statefulset", "statefulsets", "sts"],
    &["daemonset", "daemonsets", "ds"],
    &["replicaset", "replicasets", "rs"],
    &["job", "jobs"],
];

/// The canonical label of a forward target as Capstan writes it in
/// `ForwardInfo::target`: `svc/api` → `service/api`, `deploy/api` →
/// `deployment/api`, a bare name → `pod/<name>`. `None` when the kind isn't
/// one a forward can target or the name is empty.
pub fn target_label(text: &str) -> Option<String> {
    let text = text.trim();
    let (kind, name) = match text.split_once('/') {
        Some((kind, name)) => {
            let kind = kind.trim().to_ascii_lowercase();
            let canonical = KINDS
                .iter()
                .find(|names| names.contains(&kind.as_str()))
                .map(|names| names[0])?;
            (canonical, name.trim())
        }
        None => ("pod", text),
    };
    (!name.is_empty() && !name.contains('/')).then(|| format!("{kind}/{name}"))
}

/// A cluster service, as another app's file names it: what to forward
/// (`capstan`), where (`context`, `namespace`) and which `port`. Every part
/// is required, so the [identity](Self::identity) doesn't depend on
/// defaults that can change (the kubeconfig's namespace, a Service's first
/// port).
///
/// ```toml
/// base_url = { capstan = "svc/api", context = "kind-dev", namespace = "shop", port = 8080 }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceRef {
    /// What Capstan forwards to: a Service (`svc/api`), a workload
    /// (`deployment/api`) or a pod (`pod/api-7d9f`, or its bare name).
    pub capstan: String,
    /// The kubeconfig context (`capstan contexts` lists them).
    pub context: String,
    /// The namespace.
    pub namespace: String,
    /// The port: a Service's own port, else the pod's.
    pub port: u16,
}

/// Why a [`ServiceRef`] can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRefError(pub String);

impl fmt::Display for ServiceRefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ServiceRefError {}

impl ServiceRef {
    /// Checks every part: a target of a kind a forward can reach, a context
    /// and a namespace, a port that isn't 0.
    pub fn check(&self) -> Result<(), ServiceRefError> {
        let err = |m: String| Err(ServiceRefError(m));
        if target_label(&self.capstan).is_none() {
            return err(format!(
                "capstan = {:?}: expected a Service (svc/NAME), a workload (deployment/NAME, \
                 statefulset/NAME, ...) or a pod",
                self.capstan
            ));
        }
        for (key, value) in [("context", &self.context), ("namespace", &self.namespace)] {
            if value.trim().is_empty() {
                return err(format!("{key} must not be empty"));
            }
            if value.chars().any(char::is_control) {
                return err(format!("{key} {value:?} has control characters"));
            }
        }
        if self.port == 0 {
            return err("port must not be 0".to_owned());
        }
        Ok(())
    }

    /// The canonical target (`service/api`), as Capstan reports it.
    pub fn label(&self) -> Option<String> {
        target_label(&self.capstan)
    }

    /// The service's identity, the same however the file spells the kind:
    /// `capstan://<context>/<namespace>/<kind>/<name>:<port>`, e.g.
    /// `capstan://kind-dev/shop/service/api:8080`. `%`, `/` and spaces in
    /// the context, namespace and name are percent-encoded (an EKS context
    /// is `arn:aws:eks:...:cluster/prod`), so it parses back unambiguously
    /// ([`parse_identity`](Self::parse_identity)). Callers use it where a
    /// host would go: a secret's binding, a policy's target, a fingerprint.
    pub fn identity(&self) -> String {
        let label = self
            .label()
            .unwrap_or_else(|| self.capstan.trim().to_owned());
        let (kind, name) = label.split_once('/').unwrap_or(("pod", label.as_str()));
        format!(
            "{SCHEME}{}/{}/{kind}/{}:{}",
            encode(self.context.trim()),
            encode(self.namespace.trim()),
            encode(name),
            self.port
        )
    }

    /// The canonical form of an identity [`identity`](Self::identity)
    /// writes, or `None` when `text` isn't one.
    pub fn parse_identity(text: &str) -> Option<String> {
        let rest = text.trim().strip_prefix(SCHEME)?;
        let (path, port) = rest.rsplit_once(':')?;
        let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
        let parts: Vec<&str> = path.split('/').collect();
        let [context, namespace, kind, name] = parts[..] else {
            return None;
        };
        let decode_part = |s: &str| decode(s).filter(|d| !d.trim().is_empty());
        let service = Self {
            capstan: format!("{kind}/{}", decode_part(name)?),
            context: decode_part(context)?,
            namespace: decode_part(namespace)?,
            port,
        };
        service.check().ok()?;
        Some(service.identity())
    }
}

/// Percent-encodes `%`, `/`, `:` (only the port follows one) and anything
/// that isn't printable ASCII but leaves the rest.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_graphic() && !matches!(c, '%' | '/' | ':') {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn svc(capstan: &str, context: &str) -> ServiceRef {
        ServiceRef {
            capstan: capstan.into(),
            context: context.into(),
            namespace: "shop".into(),
            port: 8080,
        }
    }

    #[test]
    fn labels_are_canonical() {
        assert_eq!(target_label("svc/api").as_deref(), Some("service/api"));
        assert_eq!(target_label("Service/api").as_deref(), Some("service/api"));
        assert_eq!(
            target_label("deploy/api").as_deref(),
            Some("deployment/api")
        );
        assert_eq!(target_label("api-7d9f").as_deref(), Some("pod/api-7d9f"));
        assert_eq!(target_label("po/x").as_deref(), Some("pod/x"));
        assert_eq!(target_label("configmap/x"), None);
        assert_eq!(target_label("svc/"), None);
        assert_eq!(target_label("svc/a/b"), None);
    }

    #[test]
    fn the_identity_ignores_spelling_and_round_trips() {
        let a = svc("svc/api", "kind-dev");
        assert_eq!(a.identity(), "capstan://kind-dev/shop/service/api:8080");
        assert_eq!(svc(" service/api ", "kind-dev").identity(), a.identity());
        assert_eq!(
            ServiceRef::parse_identity(&a.identity()).as_deref(),
            Some(a.identity().as_str())
        );
        // An EKS context: its `/` and `:` are encoded, so the parts stay
        // apart.
        let eks = svc("svc/api", "arn:aws:eks:us-east-1:1:cluster/prod");
        assert_eq!(
            eks.identity(),
            "capstan://arn%3Aaws%3Aeks%3Aus-east-1%3A1%3Acluster%2Fprod/shop/service/api:8080"
        );
        assert_eq!(
            ServiceRef::parse_identity(&eks.identity()).as_deref(),
            Some(eks.identity().as_str())
        );
        for bad in [
            "https://api.example.com",
            "capstan://kind-dev/shop/service/api",
            "capstan://kind-dev/shop/api:8080",
            "capstan://kind-dev/shop/configmap/api:8080",
            "capstan://kind-dev//service/api:8080",
            "capstan://kind-dev/shop/service/api:0",
        ] {
            assert_eq!(ServiceRef::parse_identity(bad), None, "{bad}");
        }
    }

    #[test]
    fn checks() {
        assert!(svc("svc/api", "kind-dev").check().is_ok());
        assert!(svc("configmap/x", "kind-dev").check().is_err());
        assert!(svc("svc/api", " ").check().is_err());
        let mut zero = svc("svc/api", "kind-dev");
        zero.port = 0;
        assert!(zero.check().is_err());
        // Every key is required, and no other key is accepted.
        let parsed: Result<ServiceRef, _> =
            serde_json::from_str(r#"{"capstan":"svc/api","context":"c","namespace":"n"}"#);
        assert!(parsed.is_err());
        let parsed: Result<ServiceRef, _> = serde_json::from_str(
            r#"{"capstan":"svc/api","context":"c","namespace":"n","port":1,"host":"x"}"#,
        );
        assert!(parsed.is_err());
    }
}
