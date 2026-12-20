# Capstan: kernel friction (wave 1)

Capstan is the third app on the Windlass kernel (`docs/plans/capstan.md`),
built only on `windlass-*` crates. This file lists each place the kernel
got in the way, what Capstan did about it, and what the kernel could do.
The rule for this wave: a kernel change only when it is generic and
Dispatcher and Quarry stay byte-identical; otherwise a workaround in
Capstan, recorded here.

The short version: the kernel was enough. Capstan needed one small kernel
addition (C1) and worked around the rest in a few dozen lines.

## Changed in the kernel

### C1: a diff had nowhere to go in an approval prompt

`approvals watch` (and `windlass approvals`) printed only the prompt line
for an approval with a resolved target. Capstan's pitch is "prod asks
every time and shows the diff": the diff was in the target's JSON
(`approvals list --json`), but not where the user answers.

**Kernel change** (`windlass_cli::console`): `print_approval_prompt` prints
a target's `detail` string, when it has one, under the prompt: dimmed,
indented, each line escaped like the prompt (`text::sanitize`, 300
characters) and at most 60 lines, then how many more there are
(`detail_lines`, tested). A naming convention on the target's JSON, not a
type change: `ApprovalContext`, `PendingApproval` and the wire are
unchanged. Dispatcher's (`request`) and Quarry's (`database`,
`neon_branch`) targets have no `detail` field, so their prompts are
byte-identical (their test suites pass unchanged).

**Next:** the app shell's approval cards (`windlass-ui`'s
`ApprovalPresenter`) could show the same field as a scrollable diff, for
Capstan's wave 3 app.

## Worked around in Capstan

### C2: resolvers that need to await

`ResolveFn` wraps a synchronous closure. Capstan's resolver asks the
cluster before the rules run (a server-side dry run for `resource.apply`,
the current replicas for `workload.scale`, the matched objects for a
selector delete, the revisions for `rollout.undo`), so it implements
`TargetResolver` by hand (`policy::Resolver`, about 15 lines with the
`Box::pin`).

**Kernel option:** `ResolveAsync(F)` for `F: Fn(&ResolveContext, &Value)
-> BoxFuture<Result<TargetCheck, ActionError>>`, or an `async fn` helper.
Small; worth it once a second app needs it.

### C3: the daemon's environment is the one that started it

Capstan reads `$KUBECONFIG` like kubectl. In-process that's the caller's;
in the daemon it's whatever the first `capstan` that started the daemon
had. A later `KUBECONFIG=other.yaml capstan ...` talks to a daemon with the
old kubeconfig. The kernel forwards only the app's secret variables
(`CallerSecretEnv`, `<PREFIX>_SECRET_*`) and a client root.

**Workaround:** documented; `context.list` shows the kubeconfig files the
process reads, and the in-process path (`--no-daemon`) always uses the
caller's. Kubeconfigs are usually one per user, so this is rare.

**Kernel option:** a per-app list of non-secret variables a client
forwards with each call (`CliApp::forward_env(["KUBECONFIG"])`, filtered
on the server like the secret ones), for apps whose state is "a file the
environment names".

### C4: MCP tool descriptions are the first sentence

`ToolCatalog::tool_for` uses the first sentence of an action's
description (plus "Needs the user's approval." for changes). The advice
that matters most for agents ("call `resource.apply` with `dry_run: true`
first") had to be in that first sentence, which made the action's own
description longer than it would be.

**Workaround:** the first sentences of `resource.apply`, `resource.get`
and `log.read` say what an agent must know; the MCP server instructions
repeat the dry-run-first rule.

**Kernel option:** an optional `Action::MCP_DESCRIPTION` (or a
`ToolCatalog` override map) when the short form needs different words.

### C5: user-only actions

The kernel has user-only *commands* (`windlass_cli::user_only`) and
denies agents through rules, but no notion of a user-only *action*.
`resource.reveal` and `context.tag` must never run for an agent, whatever a
policy file says (fixed rules can't be overridden, but defense in depth is
cheap here).

**Workaround:** fixed rules (`fixed:reveal`, `fixed:tag`), hidden from MCP
(`HiddenActions`), refused by the CLI for detected agents (`user_only`),
and the handlers check `caller().acts_for_user()` themselves.

**Kernel option:** `Action::USER_ONLY: bool`, enforced by the registry
before the policy (like `approval.*` is today) and hidden from MCP by
default.

### C6: the audit log needs the product's redaction by hand

`FileAudit::open(path)` masks with the kernel's `redact_action_input`,
not with `Product::redact_input`; an app that overrides `redact_input`
must remember `FileAudit::builder(path).redact(P::redact_input)`.
Forgetting it would put a Secret manifest's values in Capstan's audit log
(the approval prompts do use the product's).

**Workaround:** Capstan builds its audit log with `.redact(Capstan::
redact_input)`; a test checks the audit line of a Secret diff has no value.

**Kernel option:** `FileAudit::for_product::<P>(path)`, or make the
standard commands' audit helper take the product.

### C7: the e2e sandbox is copied

Each app's end-to-end tests set up the same isolation: a temp `HOME`,
`XDG_*` cleared, every agent-detection variable removed, `CI` and the
socket variable removed, `<PREFIX>_TEST_NO_RESPONDER_MS`, an empty
`PATH`, a socket path, and a `Drop` that stops (or kills) the daemon.
Capstan copied Notes' (about 60 lines) and added `WINDLASS_HOME` and
`KUBECONFIG`.

**Kernel option:** `windlass_cli::testing::Sandbox` (behind a `testing`
feature): the isolated `Command` for an `AppIdentity` and a binary, the
`pending()` / `wait_for` helpers, and daemon cleanup.

### C8: `policy.test` and the standard commands assume a workspace

`policy.test`'s input has a `workspace` field, and `commands::open` /
`commands::run` take a root. Capstan has no workspace: it passes `None`,
and the field shows up, unused, in its generated reference.

**Workaround:** none needed; it's noise in the docs.

**Kernel option:** document the field as "for apps with workspaces", or
let an app's `register_policy_actions` call say it has none.

## Not friction

- `policy_rule!` took ten conditions without strain; `Condition::check`
  messages made `policy.test` traces readable at once.
- `EnginePolicy`'s hooks covered every word Capstan wanted (prompts with
  the cluster and change, reasons for prod and protected namespaces, grant
  keys per context and verb or context and namespace).
- `approved_target` made "the context was repointed while waiting" a
  three-line check.
- The mesh, MCP over HTTP and `docs export` were one line each.
