# Capstan: kernel friction (waves 1 and 2)

Capstan is the third app on the Windlass kernel (`docs/plans/capstan.md`),
built only on `windlass-*` crates. This file lists each place the kernel
got in the way, what Capstan did about it, and what the kernel could do.
The rule for this wave: a kernel change only when it is generic and
Dispatcher and Quarry stay byte-identical; otherwise a workaround in
Capstan, recorded here.

The short version: the kernel was enough. Wave 1 needed one small kernel
addition (C1) and worked around the rest in a few dozen lines. Wave 2
(exec and port forwards) added one hook (C9) and closed C6.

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

### C9 (wave 2): work that isn't a job had no way to keep the daemon busy

A port forward must return its local URL at once and then keep running
until it is stopped. A kernel job is an invocation that ends with a
result (`JobState::Succeeded(value)`), and MCP and the CLI wait for an
action's output, so a forward can't be a job. The daemon counts jobs,
approvals and `DaemonApp::busy`, but Capstan's daemon is the kernel's
`RegistryApp`, which had no `busy` of its own: a running forward wouldn't
have kept an idle daemon from exiting (or a newer build from replacing
it), taking the forward with it.

**Kernel change:** `windlass_core::action::BackgroundWork`, a registry
service wrapping a cheap probe (`Fn() -> Vec<String>`, one phrase per
piece of work), and `RegistryApp`'s `DaemonApp::busy` (both with and
without `mcp-http`) reports it. Capstan installs one over its
`Forwards`. An app that doesn't install it is as busy as before:
Dispatcher has its own `DaemonApp`, Quarry and Notes install none (tests:
`background_work_is_busy`, and Capstan's e2e test of a 1-second idle
daemon that stays up while a forward runs and exits once it stops).

**Next:** `daemon status` could list the busy reasons (it shows clients
and jobs today); a forward is only visible through `port.list`.

### C6 (wave 2): the audit log needs the product's redaction by hand

Fixed. Wave 1 noted that `FileAudit::open(path)` masks with the kernel's
`redact_action_input`, so an app overriding `Product::redact_input` had
to remember `.redact(P::redact_input)`. Wave 2 made that matter more:
`pod.exec`'s stdin and command are masked only by Capstan's
`redact_input`.

**Kernel change:** `FileAudit::for_product::<P>(path)`, a builder that
masks as `P`'s approvals do (test: `a_products_log_masks_as_its_approvals_do`).
Capstan uses it. The kernel's default (`FileAudit::open`) is unchanged,
so Dispatcher's and Quarry's logs are byte-identical; they could switch
when they next touch their audit setup.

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

**Wave 2:** left as is. `pod.exec` and `port.forward` reuse the same
hand-written resolver, so it is still 15 lines in one place, and a
closure returning a future that borrows its arguments needs a
higher-ranked bound that makes the helper's signature harder to read than
the impl it replaces.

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

**Wave 2:** left as is. It is generic, but not small: `ActionSpec` is
built by hand in several kernel crates (the MCP client's runtime actions,
the schema export), its JSON is in every app's generated reference, and
the MCP catalog would need a new default. Wave 2 added no user-only
action (`exec -it` is a CLI refusal), so the workaround still covers two
actions.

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

### C10 (wave 2): `help <topic>` is each app's own

Dispatcher has `dispatch help agents`; Capstan wanted `capstan help
agents`. clap's built-in `help` subcommand takes only command names, so
Capstan turns it off (`disable_help_subcommand`) and adds a `Help { topic
}` command that prints its guide or walks `commands::command` for a
command's help (about 25 lines), as Dispatcher did in its own CLI.

**Kernel option:** a standard `help [TOPIC|COMMAND...]` in `windlass-cli`'s
`StandardCommand`, with topics an `AppRuntime` method returns (`agents` →
the guide text), so every app's agent guide is found the same way.

### C11 (wave 2): the setup command can't install a guide

`capstan setup` (the kernel's) writes MCP configs only. Dispatcher's
setup also installs a skill and an AGENTS.md section from its guide. For
Capstan, `setup` points at `capstan help agents` in its last line
(`AppRuntime::setup_next_steps`).

**Kernel option:** `AppRuntime::agents_guide()` used by the standard
setup to offer the same skill / AGENTS.md section Dispatcher writes.

## Not friction

- `policy_rule!` took ten conditions without strain; `Condition::check`
  messages made `policy.test` traces readable at once.
- `EnginePolicy`'s hooks covered every word Capstan wanted (prompts with
  the cluster and change, reasons for prod and protected namespaces, grant
  keys per context and verb or context and namespace).
- `approved_target` made "the context was repointed while waiting" a
  three-line check.
- The mesh, MCP over HTTP and `docs export` were one line each.
- Wave 2: `EnginePolicy` took the new verbs, rules and grant keys
  (forwards per target) as data and three `match` arms; the policy table
  test needed two new rows and no change to its harness.
