# Capstan: a Kubernetes console agents can't hurt prod with

Status: **waves 1 and 2 built, and wave 3's desktop app (December
2026).** The third app on the Windlass kernel, after Dispatcher and Quarry
(`docs/plans/windlass.md`). This file holds the product brief (copied from
the product-3 research of 2026-12-20, its sources kept and numbered `[n]`
as there), what waves 1 to 3 built and decided, and the waves ahead. Kernel friction found on the way:
`docs/plans/capstan-friction.md`.

Why Capstan was picked over the other candidates (a dev-services manager,
an OTel viewer, a secrets manager, a container GUI, an IaC workbench, ...):

- **Pick: a Kubernetes console for people and agents.** Working name
  **Capstan** (crates `capstan-*`, binary `capstan`, site
  `capstan.windlass.rs`). It is the candidate where Windlass's safety model
  matters most. Clusters have a real "prod". The dangerous verbs (delete,
  scale to 0, exec, apply, reading Secrets) are well known. kubectl's implicit
  current-context is a known footgun. Today's Kubernetes MCP servers offer
  only process-wide flags like `--read-only` or `--disable-destructive`, with
  no per-call approval, no targets and no audit [3][4][5][6]. The incumbent
  GUI, Lens, is Electron and needs a paid plan at companies over $10M revenue
  [7][8]. Box runs hundreds of microservices on Kubernetes [12][13].

## Wave 1, as built

Branch `capstan/wave-1`. Reads and policy, with the mutations defined,
gated and tested against a fake API and a real (kind) cluster.

- **Crates.** `capstan-core` (actions, policy, kube access, masking,
  `capstan.toml`, a fake Kubernetes API behind the `fake-api` feature for
  tests) and `capstan-cli` (binary `capstan`, the MCP preset). No
  `capstan-daemon`: like the Notes example, the daemon is the kernel's
  (`windlass-cli`'s standard `daemon` commands and `windlass-daemon`'s
  `RegistryApp`), so a third crate would only hold the identity, which
  `capstan-core` already has. Both `publish = false`, version 0.0.1,
  `release = false` in release-plz. They depend on `windlass-*` only.
- **Kubernetes access.** `kube` 5.3 over rustls (aws-lc-rs, the provider
  already in the tree), `k8s-openapi` 0.29 (`earliest`, 1.33). Contexts come
  from `$KUBECONFIG` (merged) or `~/.kube/config`, re-read on every call;
  clients are cached in memory, keyed by a hash of the context's kubeconfig
  entries. Exec and OIDC auth are kube's. Built-in kinds need no discovery;
  any other kind (CRDs) is found through the cluster's discovery.
- **No workspace.** Capstan's state is the kubeconfig plus the user's
  `capstan.toml` (`$CAPSTAN_CONFIG`, else `<config dir>/capstan/
  capstan.toml`), so calls name a context, not a directory, and there are no
  known roots to approve. Saved views (the brief's `capstan.toml` in a repo)
  wait for a real need.
- **Prod and protected namespaces.** A context is prod when tagged `prod`
  or `production` in `capstan.toml`, else when its name or server URL
  contains `prod` (or always, with `unknown_is_prod`). An empty tag list on
  a prod-looking context is the user's "not prod". Entries are bound to the
  context's fingerprint (server URL + kubeconfig user): a repointed context
  loses its tags, a stale `prod` tag still counts (stale tags only tighten),
  and the heuristics apply again. Protected namespaces: `kube-system`,
  `kube-public`, `kube-node-lease`, plus the file's global and per-context
  lists (`*` wildcards). `context.tag` writes the file with `toml_edit`,
  keeping comments; it is user-only.
- **Actions.** Reads: `context.list` (tags, prod and why, protected
  namespaces, server, user; `check` probes each cluster), `resource.list`
  (compact tables per kind), `resource.get` (YAML/JSON, `managedFields`
  dropped, `events`), `log.read` (pod or `kind/name` of a workload, `tail`,
  `since`, `previous`, `grep`; bounded), `event.list`, `resource.diff`
  (server-side dry-run apply, unified diff). Changes: `resource.apply`
  (server-side apply, field manager `capstan`; `dry_run` returns the diff;
  see "Fields other managers own" below),
  `resource.delete` (by name or selector), `workload.scale`,
  `workload.restart`, `rollout.undo` (Deployments: the previous or a chosen
  ReplicaSet revision, restored with a replace). User-only:
  `resource.reveal` (the brief's `secret.reveal`; `secret.*` is the
  kernel's) and `context.tag`.
- **Fields other managers own.** Most real objects were made by `kubectl
  create`/`kubectl apply` or Helm, so their fields belong to another field
  manager, and a plain server-side apply that changes one fails with a
  conflict (`Apply failed with 1 conflict: conflict with "kubectl-create"
  using v1: .data.feature_x`). Capstan takes such fields over, as `kubectl
  apply --server-side --force-conflicts` does (and as client-side `kubectl
  apply`, the default most people use, silently does): an apply or dry run
  that conflicts is sent again with `force`, and the fields it takes over
  are listed (`objects[].takes_over`: manager and fields) and named in the
  summary (`update configmap/web-config: +1 −1 lines; takes over
  .data.feature_x of configmap/web-config from kubectl-create`). Why not
  refuse, as kubectl's server-side apply does without the flag: the
  approval card is the consent, it shows the real diff and the takeover,
  and refusing would leave agents (and the user) unable to change any
  object kubectl or Helm made; a client-side diff would show something
  other than what the server applies. A takeover of a field a controller
  keeps writing (an HPA's `.spec.replicas`) is visible on the card before
  anyone allows it. What is applied is what was previewed: the handler
  dry-runs again, refuses with a conflict ("dry-run and apply again") if
  the change (summary, takeovers and changed lines) differs from the one
  the policy previewed and the user approved, and applies with the
  resourceVersions it just diffed as preconditions. There is no `force`
  input any more.
- **Secrets never reach the model.** Masked at the action boundary for
  every caller: a Secret's `data`/`stringData` values, kubectl's
  `last-applied-configuration` annotation on every object, literal env
  values whose names look like credentials; `valueFrom.secretKeyRef` and
  `envFrom` stay references. Diffs of Secrets show `•••• (changed)` without
  values. Manifests in approval inputs and audit lines are masked the same
  way (`Product::redact_input`). No kubeconfig credential is in any output,
  `Debug` or audit line (tests).
- **Policy, as data** (`capstan-core/src/policy/{fixed,builtin}.toml`,
  `CapstanRule` from `policy_rule!` with conditions `context`, `tags`,
  `prod`, `namespace`, `protected`, `kind`, `verb`, `dry_run`, `bulk`,
  `known`; `EnginePolicy` with Capstan's hooks; the user's `policy.toml`
  through the kernel's `policy.rules`/`policy.test`):

  | rule | what | decision |
  |---|---|---|
  | `fixed:approvals`, `fixed:policy`, `fixed:secrets` | `approval.*`, `policy.*`, `secret.*` | deny |
  | `fixed:reveal`, `fixed:tag` | `resource.reveal`, `context.tag` | deny |
  | `fixed:protected` | any change in a protected namespace (not a dry run) | deny |
  | `fixed:prod-delete` | `resource.delete` on prod | deny |
  | `builtin:unknown-context` | a context not in the kubeconfig | allow (the action fails) |
  | `builtin:dry-run` | `resource.apply` with `dry_run` | allow |
  | `builtin:prod-logs` | `log.read` on prod | ask; session grant per context + namespace |
  | `builtin:reads` | every read | allow |
  | `builtin:prod-changes` | any change on prod | ask every time, with the diff |
  | `builtin:bulk-delete` | a selector delete matching more than one object | ask every time |
  | `builtin:changes` | other changes | ask; session grant per context + verb |
  | `builtin:ask` | anything else | ask |

  `crates/capstan-core/tests/policy_table.txt` pins it: 3 contexts × 2
  namespaces × 14 calls × 3 callers.
- **Approval targets.** A resolver works out each agent call's
  `KubeTarget`: context, cluster host, user, fingerprint, tags, prod and
  why, namespaces, protected, kinds, object, verb, and a change summary from
  the cluster (`replicas 3 → 0`, `update deployment/api: +1 −1 lines`,
  `revision 2 → 1, images api:1.1 → api:1.0`, `3 objects (...)`); for
  `resource.apply`, the masked diff as `detail`, which `approvals watch`
  prints under the prompt (a kernel addition). Handlers get the target back
  and refuse to run if the context was repointed meanwhile, a selector
  now matches more than was approved, or an apply would now change
  something other than the previewed diff.
- **Surfaces.** `capstan contexts|get|describe|logs|events|diff|apply|
  delete|scale|restart|undo|tag|reveal` plus the kernel's standard
  commands (`daemon`, `approvals` with `--all-apps`, `mcp`, `mcp config`,
  `setup`, `actions`, `call`, `policy`, `completions`, hidden `docs
  export`). Humans get the kubeconfig's current context by default (said on
  stderr); agents must pass `--context`. The daemon joins the mesh and
  serves MCP over HTTP on 7380 (`daemon run --mcp-http`). MCP core group:
  `context.list`, `resource.list`, `resource.get`, `log.read`,
  `resource.apply` (its description says to dry-run first) and
  `resource.diff` (in place of `port.forward` until wave 2); `ops` adds the
  other changes and `event.list`; hidden: `resource.reveal`, `context.tag`,
  `policy.*`.
- **Tests.** The default suite needs no cluster: a small axum fake of the
  Kubernetes API (`capstan_core::fake`, feature `fake-api`) behind a temp
  kubeconfig: actions, masking, fingerprints, the policy table, and the
  CLI end to end (an agent waiting in the daemon, `approvals allow|deny`, a
  repointed context refusing an approved call, MCP's 6 tools). The real
  cluster suite (`tests/kind.rs`) is gated on `CAPSTAN_TEST_KUBECONFIG` and
  runs in the `capstan (kind)` job (`.github/workflows/capstan.yml`: only
  when `crates/capstan-*` change, or by hand; not required, never in the
  merge queue).
- **Generated docs.** `docs/generated/capstan/` (`capstan docs export`,
  in `scripts/generated-docs.sh`), with `capstan.toml`'s schema.

**Not in wave 1** (wave 2, below): `pod.exec` (non-interactive) and
`port.forward` kept running by the daemon, and the brief's `port.forward`
back in the MCP core group. Also later: saved views, a GPUI app (wave 3),
Helm (read-only at most), and the daemon picking up a `KUBECONFIG` that
differs from the one it started with (friction C3).

## Wave 2, as built

Branch `capstan/wave-2`: commands in pods, port forwards, and an agent's
first five minutes.

- **`pod.exec` (External).** A command in a container, non-interactive,
  through kube's exec stream (`kube` feature `ws`; the `v5.channel.k8s.io`
  protocol, so stdin can be closed). Input: `name` (a pod, or one running
  pod of a workload or Service: `deployment/api`, `svc/api`; ready pods
  first, then by name), `container` (default: the pod's
  `kubectl.kubernetes.io/default-container`, else its first), `command`
  (argv, no shell unless you run one), `stdin` (text), `timeout` (30 s by
  default, at most 10 min). Output: stdout, stderr, the exit code, the
  container used, `truncated` (each stream is cut at 64 KiB; the rest is
  drained and dropped), `timed_out` (the output before it is kept; the
  stream is closed, the command may run on), `masked`. A command that
  never ran (no such executable) fails with the runtime's message.
- **Output masking.** Before it returns, every value of every Secret the
  pod references (`env.valueFrom.secretKeyRef`, `envFrom.secretRef`,
  `secret` and projected volumes; the ones Capstan may read, decoded, line
  by line too, 4 characters or more) is replaced with `••••`, and so is
  the value of every credential-looking `NAME=value` / `NAME: value` line
  (`mask::mask_text`). For every caller, like `resource.get`; `capstan
  reveal` stays the way to see a value. In approvals and the audit log
  (`Capstan::redact_input`): `stdin` is never kept, only its length
  (`•••• (18 bytes)`), and the command's credential-looking arguments are
  masked (`--password=••••`, `--token ••••`, `DB_PASSWORD=••••`, the same
  inside an `sh -c` script; `mask::redact_command`). The approval target
  is the context, namespace, `pod/<name>` (or the workload), and the
  change line `` `ls -la /app` in container api, with 18 bytes of stdin ``.
- **Interactive `exec -it`: later.** `capstan exec -it` says to use
  `kubectl exec -it` for now. It needs a raw terminal (no crate for it in
  the tree) and is user-only by design; agents never get one.
- **Port forwards: `port.forward` (External), `port.list` (Read),
  `port.stop` (Write).** A forward binds `127.0.0.1` only (any free port by
  default, or `local_port`) and opens kube's port-forward stream per
  connection. Targets: a pod (`port`, default its first declared container
  port), a Service (`svc/api`: `port` is the Service's own, default its
  first, mapped through `targetPort`, by number or by the pod's port name,
  to one of its running pods) or a workload. The output is the forward's
  record (`ForwardInfo`: id, context, namespace, target, port, pod,
  pod_port, local_port, `address`, `url` (`http://` or `https://` only
  when the port looks like HTTP: the Service port's name or appProtocol or
  the container port's name says so, or a well-known number such as 80,
  443, 3000, 8080; a name like `postgres` or `grpc` says it isn't;
  otherwise `tcp://`), prod, started_by, connections,
  active, last_used, last_error, idle_timeout) plus `reused` and a `note`
  saying how it ends. Asking again for the same target and port returns
  the running forward (`reused: true`), so agents don't pile them up. At
  most 20 run at once.
- **Lifetime.** A forward is a task in the process that started it (a
  registry service, `forward::Forwards`), not a kernel job: a job is an
  invocation that ends with a result, and `port.forward` must return its
  URL at once. It stops on `port.stop` (by id, or `all`), when its pod is
  gone or no longer running (checked every 3 s), or after `idle_timeout`
  without a connection (30 min by default, at most 24 h); `port.list
  --stopped` shows the last 20 with why. In the daemon, running forwards
  keep it busy (no idle exit, no replacement by a newer build): Capstan
  installs the kernel's new `BackgroundWork` service, which `RegistryApp`
  reports as `DaemonApp::busy` (`port forward service/api on kind-dev at
  127.0.0.1:54321`). `capstan forward` uses the daemon (starting it), so
  the forward outlives the command; with `--no-daemon` it runs in the
  command until Ctrl-C.
- **Mesh hook.** `port.list` is a Read with a typed output
  (`PortListOutput` of `ForwardInfo`, in `docs/generated/capstan/`): any
  app on the mesh can call it on Capstan's daemon to find a forward's
  `url` (Dispatcher's "forward as an environment" later). No other app
  changed.
- **Policy rows** (all as data; the policy table now has 16 calls):

  | rule | what | decision |
  |---|---|---|
  | `fixed:protected-access` | `pod.exec` or `port.forward` in a protected namespace | deny |
  | `fixed:prod-exec` | `pod.exec` on prod | deny (the user can run `capstan exec`) |
  | `builtin:exec` | `pod.exec` elsewhere | ask every time, showing the (masked) command |
  | `builtin:prod-forward` | `port.forward` on prod | ask every time |
  | `builtin:forward` | `port.forward` elsewhere | ask; session grant per context, namespace and target (`kind-dev/default:forward:service/api`) |
  | `builtin:port-stop` | `port.stop` of forwards the caller started | allow (it closes a local port) |
  | `builtin:port-stop-others` | `port.stop` of the user's (or another agent's or app's) forward | ask; a session grant covers that forward |
  | `builtin:reads` | `port.list` (and the other reads) | allow |

  The user's own commands run everything, as before. New verbs for rules:
  `exec`, `forward`.
- **MCP.** Core (7): `context.list`, `resource.list`, `resource.get`,
  `log.read`, `resource.apply` (`dry_run: true` is the diff),
  `port.forward`, `port.stop`. `ops` (8): `pod.exec`, `resource.delete`,
  `workload.scale`, `workload.restart`, `rollout.undo`, `resource.diff`,
  `event.list`, `port.list`. `resource.diff` moved to `ops`, as the brief
  planned.
- **CLI.** `capstan exec NAME [-c C] [-i] [--timeout T] -- CMD...` (exits
  with the command's code), `capstan forward NAME [[LOCAL:]PORT]
  [--idle-timeout T]` (prints the URL), `capstan forwards [--stopped]`,
  `capstan forwards stop ID|--all`, and `capstan help agents`: a short
  guide for coding agents in the style of Dispatcher's
  (`crates/capstan-cli/src/agents-guide.txt`: what is free, what asks,
  dry-run first, how prod works, what is never allowed, exit codes).
  `capstan setup` is the kernel's standard one (harness detection, `mcp
  config --apply`); its last line points agents at `capstan help agents`.
- **Kernel.** `windlass_core::action::BackgroundWork` (work outside jobs
  that keeps a daemon busy; `RegistryApp::busy` reads it) and
  `FileAudit::for_product::<P>` (friction C6). Dispatcher and Quarry
  don't install the one and don't call the other: their outputs,
  snapshots and policy tables are unchanged.
- **Tests.** The fake API speaks kube's WebSocket protocols
  (`fake/stream.rs`: `exec` with `echo`, `cat`, `env` with Secret
  references resolved, `hostname`, `seq`, `sleep`, `exit`, `fail`;
  `portforward` answering one HTTP request per connection, refusing
  undeclared ports), so the default suite drives kube's real client:
  masking, exit codes, stdin and its audit line, size and time bounds,
  forwards to a Service's named port, reuse, `port.stop`, a deleted pod and
  the idle timeout ending a forward (`tests/pods.rs`); the policy table and
  its grant keys and prompts; end to end, an agent's exec waiting for
  `approvals allow` with a masked prompt, a prod exec denied, and a
  forward that outlives `capstan forward`, keeps a 1-second-idle daemon
  alive, and lets it exit once stopped. The kind suite adds nginx: `exec`
  (`echo`, `env` masked, stderr and exit 4, stdin, a timeout) and an HTTP
  GET through a forward to `svc/web` (port 8080 → named port `http`).

## Wave 3: the desktop app, as built

Branch `capstan/app` (C3-A). `crates/capstan-app`, binary `capstan-app`
(`0.0.1`, `publish = false`, `release = false`), on `windlass-ui` and
`capstan-core` only. Run it with `cargo run -p capstan-app`.

- **Connection.** `windlass_ui::AppConnection` with Capstan's identity:
  the daemon first (started with `capstan daemon start`, the `capstan`
  binary next to the app or on `PATH`, replaced when outdated), else an
  embedded registry (the user's kubeconfig, `capstan.toml`, policy file
  and product-masked audit log, an interactive broker) on a
  `RuntimeBackend`; `CAPSTAN_NO_DAEMON=1` forces it. The window calls
  only Capstan's actions, as `Caller::Ui`: it never opens a kube client.
- **Header and context picker.** The context shown is always in the
  header, with its badge: red **PROD** for a context tagged `prod` (or
  `production`), yellow **PROD?** for one that is prod by its name, server
  URL, `unknown_is_prod` or an unusable capstan.toml, and the header's
  border in the same colour. The picker (⌘⇧K) lists every context with its
  badge, server URL, user, tags and why it is prod; switching is a click on
  "Use" (and a notice saying where it went), "Tag…" sets tags
  (`context.tag`, user-only). The first context is the one shown last
  (`$CAPSTAN_APP_CONFIG`, else `<config>/capstan/app.json`), else the
  kubeconfig's current.
- **Resource browser.** Kinds on the left (Pods, Deployments,
  StatefulSets, Services, ConfigMaps, Secrets, Ingresses, Jobs, Nodes,
  Events), a namespace select (with "All namespaces", which adds the
  NAMESPACE column), and the virtualized grid of `resource.list`'s
  columns. Refresh with ⌘R; auto-refresh every 5 s (a header checkbox;
  remembered) while the window is drawn and the browser shown; the picked
  row stays picked across refreshes.
- **Detail.** The picked object's YAML (`resource.get`, Secret values and
  credential-looking env values masked) and events; Logs (`log.read`: the
  container, tail, since, previous; "follow" re-reads every 2 s); Exec (a
  command line, quoted words, no shell and no terminal, over `pod.exec`:
  stdout, stderr, exit code, what was masked). A Secret's "Reveal…" asks
  first, then calls `resource.reveal` (user-only) and shows the values in
  a warning box until another object is picked.
- **Changes.** On a workload: Scale… (the replicas, then a confirm with
  `replicas 3 → 5`), Restart, Undo (the current revision), Forward…,
  Delete… (a confirm; on a prod context, the object's name typed). The
  apply panel (⌘2): paste a manifest, "Dry run" (`resource.apply` with
  `dry_run`) shows the summary and the server-side diff, and "Apply…" is
  enabled only for the manifest that was dry-run; it confirms with the
  same diff (`ui::open_diff_confirm_dialog`) and applies.
- **Port forwards** (⌘3): `port.list`'s forwards (URL, or `127.0.0.1:PORT`
  for a port that doesn't look like HTTP; target, pod and port, who
  started it, connections, last error, prod badge) with "Open in browser"
  (HTTP only, else "Copy address") and Stop (`port.stop`). They run in the daemon, so they outlive
  the window.
- **Approvals.** The shell's stack with `CapstanPresenter`: the context
  (and cluster host; PROD emphasized, with its reason), acting user,
  namespace ("protected" emphasized), object or selector count, verb (dry
  runs marked), the change summary, and for `resource.apply` the masked
  diff on the card (`ApprovalPresenter::diff`, a `windlass-ui` addition,
  friction C12). An approved change re-reads the table and forwards.
- **Status bar, palette, settings.** Daemon or embedded, the context and
  namespace (red on prod), forwards, auto-refresh, the approvals badge.
  The palette (⌘K) has every Capstan action (its input inferred from the
  context, namespace and picked object; reads with everything they need
  run at once) and the UI commands ("Show Pods", "Switch Context…", ...).
  Settings (⌘,) is the kernel's frame (where actions run, policy, audit,
  the app config) plus a Kubernetes section (kubeconfig files read,
  capstan.toml and its error, the shown context's protected namespaces)
  and the context tags, each with a user-only Untag (`context.tag` with
  `[]`, after a confirm that says what it does to a prod-looking name).
- **Tests** (`src/app/tests.rs`, GPUI on the embedded registry over
  `FakeApi`; temp kubeconfig and capstan.toml, no policy or audit file,
  no daemon, no app config, nothing read from the environment): the prod
  badges and an explicit switch; pods listed in the grid (and every
  namespace, and a pod's logs); a Secret's YAML masked (and revealed only
  on request, dropped with the selection); the user's scale running
  without an approval and the table showing `3/5`; an agent's apply
  raising a card with its context and diff, applying once allowed; the
  user's dry run then apply; exec output; a forward listed, then stopped.
- **Not yet:** a watch instead of polling, multi-pod log follow with
  search, "copy as `capstan` command", CRD kinds in the list (they work
  from the palette), an interactive shell, and opening a forward in
  Dispatcher or Quarry (the mesh, C3-B).

## Product brief: Capstan

### Name

| Name | `<name>-core` on crates.io | bare crate | `<name>.windlass.rs` | Notes |
|---|---|---|---|---|
| **capstan** (pick) | free (404) | taken: an unrelated NURBS/CAD library from 2020 (same situation as `quarry`) | free (no DNS record) | A capstan is the windlass's vertical-axis sibling, which keeps the naming family. A search finds no Kubernetes tool with this name. `capstan-cli`, `capstan-app` and `capstan-daemon` are free too. |
| hawser | free | taken (a multi-repo tool) | free | the rope that moors a ship |
| bosun | free | taken (a device-provisioning MCP) | free | Stack Overflow's old monitoring tool was also called Bosun |
| davit | free | **taken by a Kubernetes utility crate** (updated 2026-12) | — | avoid: it would be confused with that crate |

Checked on 2026-12-20 with `https://crates.io/api/v1/crates/<name>` and a
generic User-Agent.

### Pitch

**Capstan: the Kubernetes console your coding agent can't hurt prod with.**
It is native and fast. Every call names its cluster. Reads are free, changes
show a diff and ask, prod asks every time, and Secrets never reach the model.

### Core actions (v0.1)

Every call takes an explicit `context`. There is no implicit current-context
for agents, which removes the main footgun. Humans in the CLI get the
kubeconfig's current context as the default, and it is always printed.

| Action | Side effect | What it does |
|---|---|---|
| `context.list` | Read | kubeconfig contexts, Capstan tags (`prod`, `staging`...), server host, reachability, user identity |
| `resource.list` | Read | list any kind (namespaced or not) with selectors; compact table output (name, status, age, key columns), not full YAML |
| `resource.get` | Read | one object as YAML or JSON with `managedFields` stripped; `events: true` adds its events and `related: true` its owned pods; **Secret `data` is always masked** |
| `log.read` | Read | logs for a pod, container or workload (all its pods): `tail`, `since`, `grep`, `previous`; a bounded snapshot, never an endless stream to agents |
| `resource.diff` | Read | server-side dry-run apply, returning a diff against the live object (and the fields it would take over from other managers) |
| `resource.apply` | Write | server-side apply (field manager `capstan`, taking over fields kubectl or Helm own); the approval card shows the diff and the takeover |
| `resource.delete` | Write | delete by name or selector; the target includes the count of matched objects |
| `workload.scale` | Write | Deployment/StatefulSet replicas, from → to |
| `workload.restart` | Write | rollout restart |
| `rollout.undo` | Write | roll back to the previous or a chosen revision |
| `pod.exec` | External | non-interactive command in a container (an interactive shell is app-only) |
| `port.forward` | External | start a forward as a daemon job and return the `localhost:port`; `port.stop` / `port.list` |
| `context.tag` | Write | set tags or a protected-namespaces list in `capstan.toml` (user-only for agents) |
| `secret.reveal`* | Read (sensitive) | show a Secret's values in the app or a TTY; **user-only** |

\* Name collision: the kernel reserves `secret.*` for the keychain actions.
Call this one `kube_secret.reveal`, or make it a `reveal: true` flag on
`resource.get` that only humans may set. Decide in wave 1.

### Workspace

A `capstan.toml` lives in a repo or in `~/.config/capstan/`. Its contents:
- context tags and globs, such as `[contexts."*-prod*"] tags = ["prod"]`
- protected namespaces (default `kube-system`, `kube-public`, `cert-manager`,
  `istio-system`)
- saved views (kind + selector + columns)

kubeconfig stays the source of truth for clusters and credentials. Capstan
never copies tokens into its files. Exec-plugin tokens are cached in memory
only.

### Policy and approvals

**"Prod"** means any of these:
- a context tagged `prod` (explicit tag, or a name or server-URL glob in
  `capstan.toml`)
- a server host matching a configured pattern
- the context has no tag and `unknown_is_prod = true` (an option for
  cautious users)

| | Non-prod context | Prod context |
|---|---|---|
| `context.list`, `resource.list`, `resource.get` (masked), `resource.diff` | **allow** | **allow** |
| `log.read` | **allow** | **ask**, session grant per context+namespace (logs may hold customer data) |
| `resource.apply`, `workload.scale`, `workload.restart`, `rollout.undo` | **ask**, session grant per context+namespace+kind | **ask every time** (no grant, `scope: None`); card shows the diff |
| `resource.delete` | **ask** (no grant if the selector matches more than 1 object) | **deny** for agents; humans confirm |
| `pod.exec` | **ask every time** | **deny** for agents |
| `port.forward` | **ask**, session grant per target service | **ask every time** |
| any mutation in a protected namespace | **deny** for agents | **deny** for agents |
| Secret values (`reveal`), `context.tag` | **deny** for agents and MCP (user-only) | same |

These are rules as data, in the kernel's `PolicyEngine`, with conditions
`context`, `tag`, `namespace`, `kind`, `verb`, `selector_count`. Workspace
rules may only tighten. Cross-app caller rules ("Claude Code may read
anywhere") apply when the mesh exists. Kubernetes RBAC still applies
underneath: Capstan narrows what an agent may do, never widens it.

### Approval card targets (`ApprovalTarget`)

Each card shows:
- **context** (with a PROD badge) and the **cluster host**
- the **acting identity** from kubeconfig (user or exec plugin)
- **namespace**
- **kind/name**, or the selector with the matched count ("3 pods")
- **verb**, with the side effect
- a **change summary**: `replicas 3 → 0`, `image api:1.42 → api:1.43`,
  `+12 −4 lines`, with a link to the full diff
- the **caller** (Claude Code, Codex...)

Audit lines carry the same fields. Secret values never appear: masking is
done at the action boundary.

### MCP core group (6 tools)

`context.list`, `resource.list`, `resource.get`, `log.read`, `resource.apply`
(with `dry_run: true` doing the diff, so `resource.diff` needn't be a
separate core tool), `port.forward`.

- `--tools ops` adds `resource.delete`, `workload.scale`, `workload.restart`,
  `rollout.undo` and `pod.exec`.
- Hidden from MCP: `kube_secret.reveal`, `context.tag` and `approval.*`.

### v0.1 scope

- Contexts from kubeconfig, including exec auth (EKS, GKE, OIDC via `kube`).
- Core kinds: Pods, Deployments, StatefulSets, DaemonSets, Jobs, CronJobs,
  Services, Ingresses, ConfigMaps, Secrets (masked), Nodes, Namespaces,
  Events. Any other kind (CRDs) through discovery, as generic lists and YAML
  only.
- The actions above, the policy table, approvals, audit and the 6-tool MCP
  core group.
- CLI on `windlass-cli`'s standard runtime (daemon, approvals, mcp, mcp
  config, setup, docs export).
- GPUI app (wave 3).

**Non-goals:**
- Helm management (read-only release list at most).
- Metrics charts (Prometheus).
- Multi-cluster diff.
- Interactive shell for agents.
- Cloud consoles (AWS/GCP resources).
- Cluster provisioning.
- Manifest authoring or editor features.
- A web UI.
- Windows support in v0.1.

### GPUI app screens (on `windlass-ui`)

1. **Cluster sidebar:** contexts grouped by tag, prod in a warning colour,
   reachability, namespace picker.
2. **Resource table:** kind switcher from the palette, live watch through
   kube runtime `watcher`, filter, columns per kind. Built on the data grid
   that Quarry added to `windlass-ui`.
3. **Object detail:** YAML (masked) with an events tab, related pods and a
   "copy as `capstan` command" button.
4. **Logs:** multi-pod follow, search, `previous` toggle, time range.
5. **Diff and apply:** paste or open a manifest, see the server-side diff,
   then apply. The same view is used in approval cards.
6. **Port-forwards panel:** active forwards, open in Dispatcher, connect in
   Quarry.
7. Kernel pieces: approvals stack, palette, settings, status bar.

### Mesh integrations (once the mesh exists)

**Done** (`mesh/capstan-integrations`; ARCHITECTURE.md §2b "App mesh", §5
"Forwards", §15 "Capstan on the mesh"). Each one is opt-in and weakens
neither app's policy: the calling app's rules and secret bindings name the
service (`capstan://<context>/<namespace>/<kind>/<name>:<port>`), never the
forward's loopback port; Capstan sees `app:dispatcher` / `app:quarry` and
asks as for any agent unless the user's Capstan rules trust them; an
agent's call goes through `port.forward` (Capstan's policy) every time,
even when the user's forward runs. Capstan's contract for them is the
`capstan-api` crate.

- **Dispatcher.** An environment's `[forwards]` names services:
  `api = { capstan = "svc/api", context = "kind-dev", namespace = "shop",
  port = 8080 }`; `{{api}}/users` begins a request's URL, and the send goes
  through a forward from Capstan. Later: the response request-id opening
  `log.read` with `grep` ("show the logs for this 500").
- **Quarry.** A connection with `via = { capstan = "svc/postgres", context =
  "...", namespace = "...", port = 5432 }` gets a forward when it connects.
  It **inherits the `prod` tag** from the Capstan context (`context.list`,
  asked before every agent call is decided; unknown counts as prod), so one
  tag governs both apps, and its password is bound to the service.
- **Trusting an app** (Capstan's `policy.toml`):

  ```toml
  [[rule]]
  caller = "mcp:app:dispatcher"   # one rule per app (`mcp:app:quarry`)
  action = "port.forward"
  prod = false
  decision = "allow"
  note = "Dispatcher may forward to non-prod services"
  ```
- **One approvals inbox.** An agent session that touches a prod cluster and a
  prod DB sees both requests in a single panel.
- **Runner-up hook.** A later dev-services app (or Capstan local mode) shares
  the same logs and port-forward model.

### Top risks

1. **Scope creep.** Kubernetes is enormous. Mitigation: core kinds plus
   generic discovery; Helm, metrics and CRD-specific UIs are non-goals.
2. **Auth variety.** Exec plugins, OIDC, cloud SSO and corporate proxies.
   Mitigation: use `kube`'s kubeconfig loader as-is, and give
   `context.list` a reachability/auth check with actionable errors.
3. **Testing.** Unit tests use kube's mock service (tower-test). Integration
   runs against kind/k3d in a separate, path-filtered CI job (as Quarry's
   databases job should be), gated on `CAPSTAN_TEST_KUBECONFIG`.
4. **"Just use k9s".** Capstan must be as fast on the keyboard as k9s, or
   people won't switch. The agent-safety story must be visible in the first
   five minutes, through `capstan setup`.
5. **Company policy.** Box may broker prod access (break-glass, read-only
   roles). Capstan must work well when RBAC says no: clear 403s and no
   retries.
6. **Monorepo load.** A third app in this repo grows CI time and churn.
   Either do the windlass repo split (wave 4) first, or give `capstan-*`
   path-filtered jobs from day one.

### Build plan, in this project's style

Each wave's workstreams run in parallel, each in its own worktree with its
own PR. Each wave also produces `docs/plans/capstan-friction.md` (kernel
friction found) and adds to the "non-domain lines" count.

**Wave 1: reads, policy and a CLI that agents can use.**

| ID | Workstream | Done when |
|---|---|---|
| C1-A | `capstan-core`: a client per context (kubeconfig + exec auth), `context.list`, `resource.list`/`get` (compact tables, `managedFields` stripped, Secrets masked), `log.read`; tests with kube's mock service | reads work against kind; no Secret value appears in any output, Debug or audit line (test) |
| C1-B | `capstan.toml` (tags, protected namespaces) and the policy rule type (`policy_rule!` with context/tag/namespace/kind/verb/count conditions) plus target resolvers | policy snapshot test pins the table above; `policy.test` explains each decision |
| C1-C | `capstan-cli` and `capstan-daemon` on `windlass-cli`'s standard runtime, with the MCP preset (6-tool core group), `docs export`, and a kind CI job (path-filtered) | `capstan mcp config --client claude-code` works end to end; the reads run under Claude Code with no prompts |

**Wave 2: mutations behind approvals.**

| ID | Workstream | Done when |
|---|---|---|
| C2-A | `resource.diff`/`apply` (server-side, dry-run), `workload.scale`/`restart`, `rollout.undo`, `resource.delete`, each with a change summary in its `ApprovalTarget` | prod asks every time, protected namespaces deny, agent delete on prod is denied (tests) |
| C2-B | `pod.exec` (non-interactive) and `port.forward` as daemon jobs counted in `DaemonApp::busy` | a forward survives the client exiting and stops with `port.stop`; the daemon doesn't exit while a forward is running |
| C2-C | `capstan setup`, the README "for agents" guide, generated reference pages | a new user goes from install to an agent reading a cluster in under 5 minutes |

**Wave 3: desktop, mesh and release.**

| ID | Workstream | Done when |
|---|---|---|
| C3-A | `capstan-app` on `windlass-ui`: the 7 screens; a diff view in approval cards (a kernel addition if Quarry can reuse it) | the app answers approvals from CLI and MCP callers |
| C3-B | Mesh: kernel discovery (`~/.windlass/apps/*.json`), cross-app calls and the single inbox, then the Dispatcher and Quarry integrations above | Quarry connects through a Capstan forward and inherits `prod` |
| C3-C | `windlass-rs/capstan` repo, DMG + brew (`windlass-rs/tap/capstan`), `capstan.windlass.rs` | `brew install windlass-rs/tap/capstan` works |

Prerequisite (not a Capstan workstream): Quarry v0.1 shipped (repo, release,
site) before C3 starts.

## Sources

1. Windlass principles: https://windlass.rs/principles/ ; plan: `docs/plans/windlass.md` (repo)
2. Kubernetes MCP safety modes overview (Flux159, manusa, rohitg00, tamcore, EKS, dockndevai): https://www.cloudbolt.io/kubernetes-resource-optimization-platforms/kubernetes-mcp-server/
3. Flux159 mcp-server-kubernetes (`ALLOW_ONLY_READONLY_TOOLS`, `ALLOW_ONLY_NON_DESTRUCTIVE_TOOLS`): https://github.com/Flux159/mcp-server-kubernetes , https://raw.githubusercontent.com/Flux159/mcp-server-kubernetes/main/ADVANCED_README.md
4. manusa kubernetes-mcp-server (Go, Apache-2.0, ~2.3k stars, "best-effort" guardrails, rely on RBAC, redaction only of log notifications, multi-context): https://github.com/manusa/kubernetes-mcp-server
5. rohitg00 kubectl-mcp-server safety modes: https://glama.ai/mcp/servers/@rohitg00/kubectl-mcp-server/blob/d49f2d9460d687c96b0f040a37f413432e09cd82/kubectl_mcp_tool/safety.py ; tamcore kubectl-mcp flags: https://awesome.ecosyste.ms/projects/github.com%2Ftamcore%2Fkubectl-mcp
6. @dockndevai/mcp-kubernetes modes and protected namespaces: https://socket.dev/npm/package/@dockndevai/mcp-kubernetes ; read-only server: https://glama.ai/mcp/servers/@patrickdappollonio/mcp-kubernetes-ro/blob/50b389e86bc1262d47dd723852fa72b7cc2ef64b/README.md
7. Lens pricing (paid above $10M revenue or funding): https://lenshq.io/pricing/ , https://k8slens.dev/pricing ; review on the move away from open source: https://makerstack.co/reviews/lens-review/
8. Electron vs native Kubernetes GUIs (memory): https://krust.pages.dev/blog/electron-vs-native-kubernetes-gui ; k9s vs Lens vs Headlamp: https://sumguy.com/k9s-vs-lens-vs-headlamp/
9. Freelens, OpenLens decline, Electron, Headlamp CNCF, Radar, Seabird: https://dev.to/alexandrev/radar-a-new-kubernetes-ide-worth-knowing-about-vs-openlens-freelens-4bma ; https://alternativeto.net/software/freelens
10. k9s Apache-2.0: https://www.opensourcealternatives.to/item/k9s , https://doolpa.com/article/k9s
11. Krust (Rust + Swift Kubernetes IDE, Pro tier with AI agent): https://dev.to/chonle/i-built-a-kubernetes-ide-in-rust-swift-because-lens-was-eating-my-ram-1d41
12. Box Kubernetes case study (hundreds of microservices): https://kubernetes.io/case-studies/box ; https://blog.box.com/kubernetes-box-microservices-maximum-velocity
13. Box kube-applier: https://blog.box.com/introducing-kube-applier-declarative-configuration-kubernetes ; Box Kubernetes PaaS job post: https://job-boards.greenhouse.io/boxinc/jobs/7580025
14. Lens MCP server (read-only only): https://docs.k8slens.dev/k8slens/mcp-server/ ; Lens Prism: https://docs.k8slens.dev/k8slens/lens-prism/
15. kube-rs (CNCF sandbox, 5.x, watcher): https://docs.rs/crate/kube/5.2.0 , https://www.cncf.io/projects/kube-rs/ ; release cadence: https://kube.rs/release-process/
17. process-compose (Go, Apache-2.0, ~3k stars, TUI, REST API, probes): https://github.com/F1bonacc1/process-compose ; v1.110.0: https://pkg.go.dev/github.com%2FF1bonacc1%2Fprocess-compose
18. pitchfork (Rust, MIT, ready checks, ports and proxy, MCP, TUI and web UI): https://github.com/jdx/pitchfork , https://pitchfork.jdx.dev/guides/mise-integration
19. process-compose MCP server (control tools opt-in, "full process-management access", no approvals): https://f1bonacc1.github.io/process-compose/mcp-server/ ; MCP announcement: https://f1bonacc1.github.io/process-compose/blog
20. pm2 AGPL-3.0: https://npmjs.com/pm2 , https://dev.snyk.io/advisor/npm-package/pm2
21. Overmind (tmux): https://github.com/DarthSim/overmind ; https://recca0120.github.io/en/2026/04/16/overmind-procfile-process-manager/
22. mprocs / dekit (Rust, MIT): https://github.com/pvolok/mprocs
23. decompose (Rust, agent-oriented, 0.2): https://docs.rs/crate/decompose/0.2.0/source/README.md
24. Claude Code duplicate dev servers on port conflicts: https://claudeissues.com/issue/9780-bug-claude-fails-to-track-background-dev-server-processes-starts-duplicates-on-p ; hang with Next.js: https://claudeissues.com/issue/20140-bug-claude-code-hangs-with-next-js-dev-server-run-in-background
25. Port conflict diagnosis request: https://claudeissues.com/issue/62832-improvement-diagnose-port-conflicts-by-checking-if-the-project-itself-is-already ; Cursor holding ports: https://forum.cursor.com/t/cursor-occupying-ports-and-not-freeing-up-when-the-terminal-window-is-killed/134793
26. Aspire standalone dashboard: https://aspire.dev/dashboard/standalone/
27. Aspire dashboard and AI coding agents / MCP: https://aspire.dev/dashboard/ai-coding-agents/ , https://aspire.dev/get-started/aspire-mcp-server/
28. otel-desktop-viewer (Go): https://pkg.go.dev/github.com/CtrlSpice/otel-desktop-viewer ; otel-tui: https://github.com/ymtdzzz/otel-tui/wiki ; otelite: https://docs.rs/crate/otelite/0.1.8/source/README.md
29. 1Password Environments MCP (Codex, Cursor; doesn't return values): https://1password.com/press/2026/may/openai-codex-integration , https://1password.com/blog/the-1password-environments-mcp-server-is-now-on-cursor-marketplace
30. Doppler for agents: https://doppler.com/agents
31. Infisical, agents reading `.env`: https://infisical.com/blog/your-ai-coding-agent-is-reading-your-env-file
32. Bitwarden, agents reading `.env`: https://bitwarden.com/blog/secure-ai-agent-access-with-secrets-manager/ ; Sonar: https://www.sonarsource.com/blog/your-secrets-are-leaking-to-ai-coding-agents/
33. Proxyman MCP: https://docs.proxyman.com/mcp ; https://mcpservers.org/servers/proxyman-mcp
34. mitmproxy_rs (Rust parts of mitmproxy): https://github.com/mitmproxy/mitmproxy_rs (via https://awesome.ecosyste.ms/projects/github.com%2Fmitmproxy%2Fmitmproxy_rs)
35. hudsucker: https://docs.rs/crate/hudsucker/latest ; 35b. bollard 0.21: https://docs.rs/crate/bollard/latest
36. GitButler is Fair Source (FSL): https://blog.gitbutler.com/gitbutler-is-now-fair-source
37. Cursor acquires Graphite: https://cursor.com/blog/graphite , https://techcrunch.com/2025/12/19/cursor-continues-acquisition-spree-with-graphite-deal
38. GitHub MCP server read-only mode and toolsets: https://raw.githubusercontent.com/github/github-mcp-server/main/docs/server-configuration.md , https://github.blog/changelog/2025-12-10-the-github-mcp-server-adds-support-for-tool-specific-configuration-and-more
39. Docker Desktop licence (250 employees / $10M): https://docs.docker.com/subscription/desktop-license/
40. OrbStack licensing (per-user licence for commercial use): https://docs.orbstack.dev/licensing
41. Podman Desktop (Electron): https://github.com/containers/podman-desktop
42. Docker MCP Gateway (signature verification, call logging, secret blocking): https://www.docker.com/blog/docker-mcp-gateway-secure-infrastructure-for-agentic-ai/ ; https://docs.docker.com/ai/mcp-gateway/
43. Docker MCP Toolkit FAQ ("best-effort" catalog security): https://docs.docker.com/ai/mcp-catalog-and-toolkit/faqs/
44. HashiCorp adopts the BSL: https://www.hashicorp.com/en/blog/hashicorp-adopts-business-source-license
45. Agent changed memory limits and destabilized staging (Kubernetes): https://medium.com/devsecops-ai/when-ai-gets-root-access-e6204089f194 (surfaced by search; I did not read this post in full, so the attribution of the staging incident to it is unverified)
46. PocketOS production volume deleted by an agent: https://devops.com/when-ai-goes-really-really-wrong-how-pocketos-lost-all-its-data/ ; https://www.oreilly.com/radar/when-an-agent-deletes-the-production-database/

Notes on source quality:
- Pricing figures from third-party review sites conflict. The brief only
  claims what the vendors' own pages say.
- [45] is a secondary blog post.
- Star counts are snapshots from the GitHub pages fetched on 2026-12-20.
- The Electron memory numbers in [8] are single-author benchmarks:
  directional only.
