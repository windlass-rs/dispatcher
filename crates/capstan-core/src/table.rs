//! Compact tables for `resource.list` and `event.list`: the columns people
//! look at per kind (kubectl's, roughly), never full objects. Agents read
//! a dozen short rows instead of kilobytes of YAML.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// The columns of `kind` after NAME (and NAMESPACE, when listing across
/// namespaces).
pub fn columns(kind: &str) -> Vec<&'static str> {
    match kind {
        "Pod" => vec!["READY", "STATUS", "RESTARTS", "AGE", "NODE"],
        "Deployment" => vec!["READY", "UP-TO-DATE", "AVAILABLE", "AGE", "IMAGES"],
        "StatefulSet" => vec!["READY", "AGE", "IMAGES"],
        "DaemonSet" | "ReplicaSet" => vec!["DESIRED", "CURRENT", "READY", "AGE"],
        "Job" => vec!["COMPLETIONS", "AGE"],
        "CronJob" => vec!["SCHEDULE", "SUSPEND", "LAST SCHEDULE", "AGE"],
        "Service" => vec!["TYPE", "CLUSTER-IP", "PORTS", "AGE"],
        "Ingress" => vec!["HOSTS", "AGE"],
        "ConfigMap" => vec!["DATA", "AGE"],
        "Secret" => vec!["TYPE", "DATA", "AGE"],
        "Node" => vec!["STATUS", "ROLES", "VERSION", "AGE"],
        "Namespace" => vec!["STATUS", "AGE"],
        "Event" => vec!["TYPE", "REASON", "OBJECT", "MESSAGE", "AGE"],
        "PersistentVolumeClaim" => vec!["STATUS", "VOLUME", "CAPACITY", "AGE"],
        _ => vec!["AGE"],
    }
}

fn s(v: &Value, pointer: &str) -> String {
    match v.pointer(pointer) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn n(v: &Value, pointer: &str) -> i64 {
    v.pointer(pointer).and_then(Value::as_i64).unwrap_or(0)
}

fn len(v: &Value, pointer: &str) -> usize {
    match v.pointer(pointer) {
        Some(Value::Object(m)) => m.len(),
        Some(Value::Array(a)) => a.len(),
        _ => 0,
    }
}

fn or_none(text: String) -> String {
    if text.is_empty() {
        "<none>".into()
    } else {
        text
    }
}

/// The images of a pod template's containers.
fn images(v: &Value, template_spec: &str) -> String {
    v.pointer(&format!("{template_spec}/containers"))
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .filter_map(|c| c.get("image").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}

/// One row of `kind`: the values of [`columns`].
pub fn row(kind: &str, v: &Value, now: SystemTime) -> Vec<String> {
    let age = age(v.pointer("/metadata/creationTimestamp"), now);
    match kind {
        "Pod" => {
            let statuses = v
                .pointer("/status/containerStatuses")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let total = len(v, "/spec/containers");
            let ready = statuses
                .iter()
                .filter(|c| c.get("ready").and_then(Value::as_bool) == Some(true))
                .count();
            let restarts: i64 = statuses
                .iter()
                .map(|c| c.get("restartCount").and_then(Value::as_i64).unwrap_or(0))
                .sum();
            let waiting = statuses.iter().find_map(|c| {
                c.pointer("/state/waiting/reason")
                    .or_else(|| c.pointer("/state/terminated/reason"))
                    .and_then(Value::as_str)
            });
            let status = if v.pointer("/metadata/deletionTimestamp").is_some() {
                "Terminating".to_owned()
            } else {
                waiting.map_or_else(|| s(v, "/status/phase"), str::to_owned)
            };
            vec![
                format!("{ready}/{total}"),
                status,
                restarts.to_string(),
                age,
                or_none(s(v, "/spec/nodeName")),
            ]
        }
        "Deployment" => vec![
            format!(
                "{}/{}",
                n(v, "/status/readyReplicas"),
                n(v, "/spec/replicas")
            ),
            n(v, "/status/updatedReplicas").to_string(),
            n(v, "/status/availableReplicas").to_string(),
            age,
            images(v, "/spec/template/spec"),
        ],
        "StatefulSet" => vec![
            format!(
                "{}/{}",
                n(v, "/status/readyReplicas"),
                n(v, "/spec/replicas")
            ),
            age,
            images(v, "/spec/template/spec"),
        ],
        "DaemonSet" => vec![
            n(v, "/status/desiredNumberScheduled").to_string(),
            n(v, "/status/currentNumberScheduled").to_string(),
            n(v, "/status/numberReady").to_string(),
            age,
        ],
        "ReplicaSet" => vec![
            n(v, "/spec/replicas").to_string(),
            n(v, "/status/replicas").to_string(),
            n(v, "/status/readyReplicas").to_string(),
            age,
        ],
        "Job" => vec![
            format!(
                "{}/{}",
                n(v, "/status/succeeded"),
                v.pointer("/spec/completions")
                    .and_then(Value::as_i64)
                    .unwrap_or(1)
            ),
            age,
        ],
        "CronJob" => vec![
            s(v, "/spec/schedule"),
            v.pointer("/spec/suspend")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                .to_string(),
            or_none(
                v.pointer("/status/lastScheduleTime")
                    .map(|t| self::age(Some(t), now))
                    .unwrap_or_default(),
            ),
            age,
        ],
        "Service" => {
            let ports = v
                .pointer("/spec/ports")
                .and_then(Value::as_array)
                .map(|ps| {
                    ps.iter()
                        .map(|p| {
                            let port = s(p, "/port");
                            let node = s(p, "/nodePort");
                            let proto = s(p, "/protocol");
                            let proto = if proto.is_empty() {
                                "TCP".into()
                            } else {
                                proto
                            };
                            if node.is_empty() {
                                format!("{port}/{proto}")
                            } else {
                                format!("{port}:{node}/{proto}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            vec![
                or_none(s(v, "/spec/type")),
                or_none(s(v, "/spec/clusterIP")),
                or_none(ports),
                age,
            ]
        }
        "Ingress" => {
            let hosts = v
                .pointer("/spec/rules")
                .and_then(Value::as_array)
                .map(|rs| {
                    rs.iter()
                        .map(|r| {
                            let h = s(r, "/host");
                            if h.is_empty() { "*".into() } else { h }
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            vec![or_none(hosts), age]
        }
        "ConfigMap" => vec![(len(v, "/data") + len(v, "/binaryData")).to_string(), age],
        "Secret" => vec![
            or_none(s(v, "/type")),
            (len(v, "/data") + len(v, "/stringData")).to_string(),
            age,
        ],
        "Node" => {
            let ready = v
                .pointer("/status/conditions")
                .and_then(Value::as_array)
                .and_then(|cs| {
                    cs.iter()
                        .find(|c| c.get("type").and_then(Value::as_str) == Some("Ready"))
                })
                .map(|c| s(c, "/status"));
            let status = match ready.as_deref() {
                Some("True") => "Ready",
                Some(_) => "NotReady",
                None => "Unknown",
            };
            let roles = v
                .pointer("/metadata/labels")
                .and_then(Value::as_object)
                .map(|labels| {
                    labels
                        .keys()
                        .filter_map(|k| k.strip_prefix("node-role.kubernetes.io/"))
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            vec![
                status.to_owned(),
                or_none(roles),
                s(v, "/status/nodeInfo/kubeletVersion"),
                age,
            ]
        }
        "Namespace" => vec![s(v, "/status/phase"), age],
        "Event" => {
            let when = v
                .pointer("/lastTimestamp")
                .filter(|t| !t.is_null())
                .or_else(|| v.pointer("/eventTime"))
                .or_else(|| v.pointer("/metadata/creationTimestamp"));
            vec![
                s(v, "/type"),
                s(v, "/reason"),
                format!(
                    "{}/{}",
                    s(v, "/involvedObject/kind").to_ascii_lowercase(),
                    s(v, "/involvedObject/name")
                ),
                crate::text::one_line(&s(v, "/message"), 160),
                self::age(when, now),
            ]
        }
        "PersistentVolumeClaim" => vec![
            s(v, "/status/phase"),
            or_none(s(v, "/spec/volumeName")),
            or_none(s(v, "/status/capacity/storage")),
            age,
        ],
        _ => vec![age],
    }
}

/// How long ago an RFC 3339 timestamp was, kubectl-style: `45s`, `12m`,
/// `5h`, `3d`. Empty when there is none.
pub fn age(timestamp: Option<&Value>, now: SystemTime) -> String {
    let Some(secs) = timestamp.and_then(Value::as_str).and_then(parse_rfc3339) else {
        return String::new();
    };
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let ago = (now - secs).max(0);
    match ago {
        0..60 => format!("{ago}s"),
        60..3600 => format!("{}m", ago / 60),
        3600..172_800 => format!("{}h", ago / 3600),
        _ => format!("{}d", ago / 86_400),
    }
}

/// Seconds since the epoch of `2024-05-01T12:00:00Z` (fractions and
/// offsets accepted; Kubernetes writes UTC).
pub fn parse_rfc3339(text: &str) -> Option<i64> {
    let (date, time) = text.split_once(['T', 't', ' '])?;
    let mut d = date.split('-');
    let (y, m, day): (i64, i64, i64) = (
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
    );
    let (clock, offset) = match time.find(['Z', 'z', '+', '-']) {
        Some(at) => (&time[..at], &time[at..]),
        None => (time, "Z"),
    };
    let clock = clock.split('.').next()?;
    let mut c = clock.split(':');
    let (hh, mm, ss): (i64, i64, i64) = (
        c.next()?.parse().ok()?,
        c.next()?.parse().ok()?,
        c.next().unwrap_or("0").parse().ok()?,
    );
    let offset_secs = match offset.chars().next() {
        Some(sign @ ('+' | '-')) => {
            let (oh, om) = offset[1..].split_once(':').unwrap_or((&offset[1..], "0"));
            let o = oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60;
            if sign == '+' { o } else { -o }
        }
        _ => 0,
    };
    Some(days_from_civil(y, m, day) * 86_400 + hh * 3600 + mm * 60 + ss - offset_secs)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use serde_json::json;

    use super::*;

    #[test]
    fn timestamps_and_ages() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2000-03-01T00:00:01Z"), Some(951_868_801));
        assert_eq!(parse_rfc3339("1970-01-01T01:00:00+01:00"), Some(0));
        let now = UNIX_EPOCH + Duration::from_secs(951_868_801 + 3 * 86_400);
        assert_eq!(age(Some(&json!("2000-03-01T00:00:01Z")), now), "3d");
        assert_eq!(age(None, now), "");
    }

    #[test]
    fn pod_rows() {
        let pod = json!({
            "spec": { "containers": [{}, {}], "nodeName": "n1" },
            "status": { "phase": "Running", "containerStatuses": [
                { "ready": true, "restartCount": 2 },
                { "ready": false, "restartCount": 1, "state": { "waiting": { "reason": "CrashLoopBackOff" } } },
            ]}
        });
        let r = row("Pod", &pod, SystemTime::now());
        assert_eq!(r[..3], ["1/2", "CrashLoopBackOff", "3"]);
        assert_eq!(columns("Pod").len(), r.len());
    }
}
