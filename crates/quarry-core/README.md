# quarry-core

This crate is a spike of **Quarry** from the Windlass plan
([`docs/plans/windlass.md`](../../docs/plans/windlass.md)): a database client
(SQLite, Postgres and MySQL/MariaDB through `sqlx`, DuckDB in-process, Neon
branches through the Neon API) whose every capability is an action on
the kernel's registry, so people, the `quarry` CLI and coding agents use the
same path, with the same approval policy and audit log.

It depends only on `windlass-core`, the kernel, with its own `Product`
(`Quarry`: event type, approval texts, `QUARRY_SECRET_` prefix) and no
`dispatcher-*` crate. The kernel provides the rule engine, the
environment and keychain secret stores, the audit file and the CLI
conventions (`windlass-keychain`, `windlass-cli`); Quarry adds its rule
conditions, resolvers, prompts and SQL masking. Every place the kernel felt HTTP- or
Dispatcher-shaped is listed in
[`docs/plans/quarry-friction.md`](../../docs/plans/quarry-friction.md).

Not released: `publish = false`, and release-plz skips it.

- Workspace: `quarry.toml`, `connections/<name>.toml`, `queries/**/*.sql`.
  Passwords (and Neon API keys) only in the secret store (`secret.set`,
  `quarry connection password <name> [--neon-api-key]`: the OS keychain),
  or for CI in the read-only `QUARRY_SECRET_<CONNECTION>` and
  `QUARRY_SECRET_<CONNECTION>_NEON_API_KEY` environment variables (the
  connection name uppercased, other characters `_`).
- Actions: `connection.list`, `connection.add`, `connection.test`,
  `schema.describe`, `query.run`, `query.explain`, `query.list`,
  `query.save`, `secret.set`, `secret.delete`, `connection.trust`,
  `workspace.init`, `workspace.add`, `policy.rules`, `policy.test`, the approval actions,
  and for Neon `branch.list`, `branch.create`, `branch.delete`,
  `branch.reset` and `connection.use_branch`.
  Agents may run `query.list`; `query.save` asks (a session grant covers
  later saves); `connection.add` asks every time and never takes a
  password.
- Safety: statements are classified with `sqlparser` (read, write, DDL,
  unknown); reads run read-only; row limit and statement timeout by default;
  agents may read, writes/DDL/unknown ask, connections tagged `prod` always
  ask; a connection's password only goes to the server the user confirmed
  for it, and a `prod` tag the user set survives edits to the file
  ("Safety, in layers").

## Engines

Each engine is a `Driver` (`engine/`): its SQL dialect, its dangerous
functions, how it connects and what it can enforce on the server, its
**capabilities**. `connection.test` reports them; the app reads
`Engine::capabilities()`.

| engine | read-only session | statement timeout | server-side row limit | cost estimate | branches |
|---|---|---|---|---|---|
| SQLite (`engine = "sqlite"`, `path`) | yes | yes | yes | no | no |
| Postgres (`engine = "postgres"`) | yes | yes | yes | partial | no |
| Neon (`engine = "postgres"` with `[neon]`) | yes | yes | yes | partial | yes |
| MySQL, MariaDB (`engine = "mysql"`) | yes | yes | partial | partial | no |
| DuckDB (`engine = "duckdb"`, `path`) | yes | yes | yes | no | no |

- **SQLite.** The file is opened read-only with `PRAGMA query_only` for
  reads. Statements step on a worker thread that stops when Quarry stops
  reading; a progress handler interrupts them at the deadline.
- **Postgres.** Reads run in `BEGIN READ ONLY` on a session with
  `default_transaction_read_only`; each query of a read goes through a
  cursor that fetches at most the limit plus one row; `statement_timeout`
  on the session. `EXPLAIN` plans carry the planner's costs.
- **MySQL and MariaDB** (MySQL 5.7+, MariaDB 10.3+; `host`, `port`
  (3306), `database`, `user` (default `root`), `sslmode`: Postgres' names
  or MySQL's, `disabled` to `verify_identity`; TLS through rustls).
  - Reads run in `START TRANSACTION READ ONLY` on a session set `READ
    ONLY`: a write or DDL fails with error 1792.
  - Timeouts: `max_execution_time` (MySQL, `SELECT` only) or
    `max_statement_time` (MariaDB, every statement), and at the deadline
    Quarry kills the connection from a second one, so a write stops too.
  - Row limits: sqlx has no server-side cursors for MySQL. Each statement
    of a read runs with `sql_select_limit` set to the rows left plus one,
    so the server stops at the limit for any top-level `SELECT`, `TABLE`
    or `VALUES` without a `LIMIT` of its own. A statement with its own,
    larger `LIMIT`, or a write script's rows, is read from the stream:
    Quarry stops reading at the limit and kills the connection unless the
    statement ended right there. The server may produce what fits in the
    network buffers before the kill stops it.
  - The session's SQL mode drops `NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES` and
    the combined modes that include it, so the server tokenizes strings,
    quoted names and statement boundaries the way the classifier did.
    Executable comments (`/*! ... */`, MariaDB's `/*M! ... */`) are
    classified as the code they hold.
  - `schema.describe` reads `information_schema` (the `schema` filter is a
    database; default: the connection's, else every non-system database).
    `query.explain` returns `EXPLAIN FORMAT=JSON` and, on MySQL 8.0.16+,
    `EXPLAIN FORMAT=TREE` as text (plain `EXPLAIN` rows on servers without
    them). MySQL won't explain a write in a read-only transaction, so
    writes are explained in a read-write one, rolled back; `EXPLAIN` never
    runs them.

- **Neon** is Postgres: its connections use the Postgres driver, and a
  `[neon]` block adds branches (below).
- **DuckDB** (`path`: a file relative to the workspace, or `:memory:`),
  through the `duckdb` crate with DuckDB bundled: an **opt-in** cargo
  feature, `duckdb` on `quarry-core`, `quarry-cli`, `quarry-daemon` and
  `quarry-app` (`cargo build -p quarry-cli --features duckdb`). It stays
  opt-in until Quarry has its own release flow, which will decide whether
  release binaries include it. Without it, `engine = "duckdb"` connections
  fail with "rebuild with `--features duckdb`"; classification and the
  policy work either way (sqlparser's DuckDB dialect is pure Rust). CI
  builds and tests it only in the `quarry (duckdb)` job: when the engine or
  the duckdb dependency changes, nightly and on manual runs.
  - Reads open the file with access mode `READ_ONLY` and
    `enable_external_access = false` (no files, URLs, other databases or
    extensions besides the database itself), extension autoloading off and
    `lock_configuration = true`, so no statement turns them back on.
    `:memory:` can't be opened read-only (it starts empty) and gets the
    rest. Agents' writes are opened read-write with the same sandbox;
    the user's own writes are not sandboxed.
  - Classification uses sqlparser's DuckDB dialect. What reaches outside
    the database is unknown, so agents are asked every time: the functions
    in `classify::DUCKDB_DANGEROUS_FUNCTIONS` (`read_csv*`, `read_parquet`,
    `parquet_*`, `read_json*`, `read_text`, `read_blob`, `read_avro`, `glob`,
    `sniff_csv`, the Excel, Iceberg, Delta and spatial readers, which also
    take `http(s)://` and `s3://` URLs through `httpfs`; `sqlite_scan`,
    `postgres_*`, `mysql_*`; `getenv`; `duckdb_secrets`, `which_secret`,
    `load_aws_credentials`; `query`, `query_table`; checkpoints), tables
    named by a path or URL (`FROM 'data.csv'`, `FROM "s3://b/x.parquet"`,
    DuckDB's replacement scans), every `COPY` (`TO` writes a file, `FROM`
    reads one), `ATTACH`/`DETACH`, `INSTALL`/`LOAD`, `EXPORT`/`IMPORT
    DATABASE`, secrets, `SET`, and `PRAGMA`s other than the introspection
    ones (`table_info`, `show_tables`, `database_size`, ...).
  - Row limits: each query of a read runs as a stream; Quarry reads the
    limit plus one row and drops the result, which stops the query.
  - Timeouts: at the deadline Quarry calls DuckDB's `interrupt()` on the
    connection.
  - `schema.describe` reads `duckdb_tables()`, `duckdb_views()`,
    `duckdb_columns()`, `duckdb_constraints()` and `duckdb_indexes()` (the
    database itself, not attached ones; `schema` filters on the schema);
    `query.explain` returns `EXPLAIN (FORMAT JSON)` and the text plan.
  - Build cost: DuckDB is C++ compiled from source. A release build of the
    crate alone takes about 3 minutes on 10 cores (~1,300 CPU-seconds) and
    a stripped binary that opens a DuckDB database is about 45 MB, most of
    it DuckDB; with it on by default, the workspace's CI jobs went from
    about 7 to 24–34 minutes, which is why it is opt-in.

## Neon branches

A Neon connection is a Postgres connection with a `[neon]` block naming
the project (and, optionally, the branch it points at). The API key is
never in the file: `quarry connection password <name> --neon-api-key`
stores it in the keychain (`QUARRY_SECRET_<NAME>_NEON_API_KEY` in CI). The
`branches` capability is then `yes`.

```toml
# connections/neon.toml: the main branch, for people
engine = "postgres"
host = "ep-cool-tree-a5x1.eu-central-1.aws.neon.tech"
database = "app"
user = "app"
sslmode = "require"
tags = ["prod"]

[neon]
project_id = "autumn-disk-484331"
# branch = "br-..."   # default: the project's default branch
```

Actions, through the Neon API (`reqwest`, rustls; no SDK). Another base
URL (a proxy) is `[neon] api_url` in `<config dir>/quarry/config.toml`,
your own settings file; never a workspace file, and never an environment
variable in a release build (`$QUARRY_NEON_API_URL` is for debug builds'
tests), since whoever sets the environment of a `quarry` process could
otherwise send it the API key:

- `branch.list`: id, name, parent, default, protected, and which one the
  connection points at.
- `branch.create`: from the connection's branch (or `parent`), now or as
  of `at` (an RFC 3339 timestamp or an LSN), with a read-write endpoint.
  Names can't start with `br-` (Quarry reads those as ids).
- `branch.delete`, `branch.reset` (to the parent's latest state; its
  changes are lost). Branches are named by id (`br-...`) or name.
- `connection.use_branch`: points a connection at a branch (rewrites
  `host` and `[neon] branch` in its file, comments kept; nothing changes in
  Neon). Branches keep their parent's roles and passwords, so the stored
  password still works.

What agents may do (rules in `policy/builtin.toml` and `fixed.toml`):

| call | decision |
|---|---|
| `branch.list` | allow |
| `branch.create` from a connection tagged `prod` | ask, every time (a branch copies prod's data) |
| `branch.create`, `branch.delete`, `branch.reset` of a branch named `agent/*` | allow |
| `branch.delete`, `branch.reset` of a branch the same caller created in this session | allow |
| `branch.create` of another name | ask; a session grant covers that connection |
| `branch.delete`, `branch.reset` of any other branch | ask, every time |
| `branch.delete`, `branch.reset` of the default branch | deny (`fixed:default-branch`) |
| `connection.use_branch` | ask, every time (it rewrites your connection file: every later call on it, yours included, hits that branch) |

A session is the life of the process that runs the actions: the daemon,
or one in-process `quarry` command (so outside the daemon only `agent/*`
names let an agent delete without asking). Which branch is the default is
known to the policy once the process has listed the project's branches;
whatever the policy said, the actions ask the Neon API before deleting or
resetting and refuse agents the default and protected branches.

The workflow: an agent tests a migration on a throwaway branch, then you
apply it to main.

```sh
# Once: a connection for agents' branches, without the prod tag.
quarry connection add scratch --engine postgres --host ep-cool-tree-a5x1.eu-central-1.aws.neon.tech \
    --database app --user app --sslmode require --neon-project autumn-disk-484331
quarry connection password scratch && quarry connection password scratch --neon-api-key

# The agent:
quarry branch create neon agent/add-orders-index     # asks once: neon is tagged prod
quarry branch use scratch agent/add-orders-index     # repoints your connection: asks every time
quarry query run scratch --file migrations/0042_orders_index.sql   # DDL: asks once per session
quarry query run scratch 'EXPLAIN SELECT * FROM orders WHERE customer_id = 7'
quarry branch delete neon agent/add-orders-index

# You, once it looks right:
quarry query run neon --file migrations/0042_orders_index.sql
```

To let agents run DDL on `scratch` without asking, add a rule to your
`policy.toml` (`connection = "scratch"`, `kind = ["write", "ddl"]`,
`decision = "allow"`): it only points where you let it, since pointing it
at any branch asks.

## Safety, in layers

1. **Classification** (`classify.rs`). Each statement is read, write, DDL
   or unknown. A statement that calls a built-in function with side effects
   (Postgres and SQLite, `classify::DANGEROUS_FUNCTIONS`:
   `pg_terminate_backend`, `pg_cancel_backend`, `pg_reload_conf`,
   `set_config`, `lo_import`, `lo_export`, `pg_read_file`, `dblink*`,
   `nextval`, `setval`, advisory locks, `load_extension`, ...; MySQL,
   `classify::MYSQL_DANGEROUS_FUNCTIONS`: `SLEEP`, `BENCHMARK`,
   `LOAD_FILE`, `GET_LOCK`, `RELEASE_LOCK`, replication waits, MariaDB's
   `NEXTVAL`/`SETVAL`, `sys_exec`, ...) is unknown, so agents are asked
   every time. So is whatever reaches the database server's files,
   programs or other servers, or hands out privileges, since a session
   grant for writes or DDL must never cover it: `COPY ... TO/FROM PROGRAM`
   (a shell command on the server) and `COPY` to or from a server file
   (`COPY ... FROM STDIN`/`TO STDOUT` stay writes), `CREATE EXTENSION`,
   foreign servers, tables and wrappers, functions in C or an untrusted
   language (`plpython3u`, ...), roles and users, `ALTER SYSTEM`.
   `EXPLAIN (ANALYZE)` of a write counts as that write. On MySQL, `SELECT
   ... INTO OUTFILE/DUMPFILE/@var`, `LOAD DATA [LOCAL] INFILE`, tables with
   `CONNECTION`, `ENGINE=FEDERATED|CONNECT` or `DATA/INDEX DIRECTORY`, `SET
   GLOBAL`, `KILL`, `DO`, `LOCK TABLES` and the like are unknown too; on
   DuckDB, `COPY`, `ATTACH`, `INSTALL`/`LOAD`, secrets and tables named by
   a path.
2. **Read-only execution** (`engine/`). Reads run in a read-only
   transaction on a read-only session (Postgres, MySQL), on a file
   opened read-only with `PRAGMA query_only` (SQLite) or opened
   `READ_ONLY` without external access (DuckDB), so a misjudged write
   fails. DuckDB runs in Quarry's own process, so agents' writes (a
   session grant, a rule of yours) get the same sandbox, read-write: no
   files, URLs, other databases or extension autoloading, configuration
   locked. Your own writes keep DuckDB's defaults.
3. **The approval policy** (`policy/`). Rules on the kernel's engine:
   agents may read; writes and DDL ask (a session grant covers that
   connection and kind); unknown statements ask every time; anything on a
   connection tagged `prod` asks every time; Neon branches as in "Neon
   branches" above; `secret.*`, `approval.*`, `policy.*` and
   `workspace.add` are the user's. The fixed and built-in
   rules are data (`policy/fixed.toml`, `policy/builtin.toml`); `quarry
   policy rules` lists them and `quarry policy test` explains a decision.
   The action runs exactly what the policy decided on: a saved query is
   read once, and the SQL an approval showed (checked by its SHA-256) is
   the SQL that runs, so a `query.save` racing the approval can't swap in
   another statement.
   Agents may only use **known workspaces** (`known.rs`): ones the user
   created (`quarry init`) or approved (`quarry workspace add`), recorded
   as id plus canonical path in `<config dir>/quarry/workspaces.json`
   (`$QUARRY_WORKSPACES_FILE`), outside every workspace; the list is the
   kernel's `KnownRoots`. A workspace an agent wrote, or a copy of an
   approved `quarry.toml` elsewhere (same id, so the same keychain
   passwords), is refused before any connection or password is touched.
4. **Trusted connections** (`trust.rs`), for the agent that can write
   your files (a coding agent whose harness auto-approves edits) without
   running anything. Connection files are in the workspace, so such an
   agent could point `host` at a server it runs and call
   `connection.test` (a read) to receive the password, or drop
   `tags = ["prod"]`. So each connection's fingerprint (engine, user, host,
   port, database, Neon project) is recorded in
   `<config dir>/quarry/trusted-connections.json`
   (`$QUARRY_TRUSTED_CONNECTIONS_FILE`), next to the known workspaces and
   outside every workspace (the kernel's `TrustedFingerprints`), and a
   password or Neon API key is only sent while the connection still has
   that fingerprint. After a change nobody's call sends it, yours
   included, until you run `quarry connection trust <name>`
   (`connection.trust`, never offered to agents); agents are told to ask
   you. `prod` and `production` tags you had are pinned in the same record
   and count whatever the file says; a tag added to the file counts at
   once, and one removed from it stops counting only when you confirm the
   connection again. `quarry connection password` stores a password only
   for a connection that still points where you confirmed it.
   `connection.use_branch` keeps a trusted connection trusted, since its
   new host comes from the Neon API for the connection's own project.
   Connections from earlier builds are recorded on the first call from
   your own client that touches them (any `quarry` command, the app),
   never on an agent's: until then agents get no password for them. Not
   covered: an agent can still add a connection under a new name (no
   password is stored for it), and a process that runs commands as you
   can change this file like any other of yours.
5. **Limits.** Rows are capped on the server: Postgres reads go through a
   cursor that fetches at most the limit plus one row (`truncated: true`
   when it was hit); SQLite stops stepping when the limit is reached;
   MySQL uses `sql_select_limit` and kills the connection where that
   doesn't apply ("Engines" above); DuckDB streams and stops reading.
   Statements time out (`statement_timeout` on Postgres,
   `max_execution_time` or `max_statement_time` plus a kill at the
   deadline on MySQL, a progress handler that interrupts SQLite and
   `interrupt()` on DuckDB, in `query.run`, `query.explain` and
   `schema.describe`).

What these layers can't see: functions defined in your own schemas or in
extensions the list doesn't name may write, call out or take locks, and a
`SELECT` that calls one classifies as a read. Layers 2 and 3 are the
defense there, and the best one is the database's own: **give agents a
connection that logs in as a read-only role.** For Postgres:

```sql
CREATE ROLE agent_ro LOGIN PASSWORD '...';
GRANT pg_read_all_data TO agent_ro;  -- Postgres 14+; or GRANT SELECT per schema
ALTER ROLE agent_ro SET default_transaction_read_only = on;
```

For MySQL or MariaDB:

```sql
CREATE USER 'agent_ro'@'%' IDENTIFIED BY '...';
GRANT SELECT, SHOW VIEW ON app.* TO 'agent_ro'@'%';  -- no FILE, PROCESS or SUPER
```

```toml
# connections/app-readonly.toml
engine = "postgres"
host = "db.internal"
database = "app"
user = "agent_ro"   # a read-only role: what the database refuses, no prompt can approve
tags = ["prod"]
```

## Your own rules

Rules in `<config dir>/quarry/policy.toml` (or `$QUARRY_POLICY_FILE`) are
checked after the fixed rules and before the built-in ones; the first that
matches an agent's call decides. Besides `id`, `note`, `caller`, `action`,
`effect`, `decision` and `allow_session`, a rule can match `connection`
(names, `*` wildcards), `kind` (`read`, `write`, `ddl`, `unknown`), `tags`
(any of them, case-insensitive), `workspace` (`approved`, `unapproved`),
`resolved`, and for Neon `branch` (branch names, `*` wildcards),
`session_branch` and `default_branch` (`true`/`false`). The file is re-read when it changes.

```toml
[[rule]]
id = "scratch-writes"
connection = "scratch"
kind = ["write", "ddl"]
decision = "allow"
note = "a throwaway database"

[[rule]]
caller = "mcp"
tags = ["customer-data"]
decision = "deny"
```

```sh
quarry policy rules
quarry policy test --caller mcp:cursor query.run '{"connection": "scratch", "sql": "DROP TABLE t"}'
```

## Audit log

Every call is appended to `<state dir>/quarry/audit.jsonl` (or
`$QUARRY_AUDIT_LOG`) by the kernel's `FileAudit`, inputs masked
(`secret.*` entirely, so passwords and Neon API keys never reach it). The string and number literals of SQL are replaced
by `?`, so `ALTER ROLE app PASSWORD 'x'` is logged as `ALTER ROLE app
PASSWORD ?` (approvals still show the SQL as written). Before a line would
take the file past 10 MB it rotates to `audit.jsonl.1`, `.1` to `.2` and so
on; three old files are kept.

## Daemon, approvals and MCP

`quarry-daemon` puts Quarry on the Windlass kernel's daemon and MCP crates
(identity `QUARRY`: socket `quarry.sock` in the `quarry` directory, its own
lock and log, `QUARRY_*` variables); `quarry-cli` uses the kernel's CLI
wiring (`windlass-cli`: daemon start/stop/status, the approvals console,
backend selection, MCP client configs). One daemon serves every workspace
of the user: the CLI and `quarry mcp` name the workspace around their
current directory (or `-w`) once, as the client root of their daemon
connection. Workspace-scoped actions also take an optional `workspace`
(the absolute path of the directory holding `quarry.toml`), which wins;
over MCP HTTP, which has no client root, the tools take it.

```sh
quarry daemon start              # or: quarry daemon run -v (foreground); restart, status, stop
quarry approvals watch           # answer agents' writes as they come (--rex: in a Rex split)
quarry approvals allow <id>      # or one at a time (list, deny, grants, revoke)
quarry mcp                       # MCP over stdio (proxies to the daemon; --no-daemon embeds)
quarry mcp config --client claude-code --apply   # diff, then merge (or `claude mcp add`)
quarry setup                     # the same for every coding agent found (--yes, --print)
quarry daemon run --mcp-http     # also MCP over streamable HTTP on 127.0.0.1:7378
quarry mcp config --client cursor --http         # an HTTP client's config (URL and token)
```

Commands use a running daemon, else run in-process (`--daemon` starts
one, `--no-daemon` forces in-process, `$CI` means in-process). In the
daemon an agent's write waits for `quarry approvals`; with nobody watching
it is denied after a few seconds and `quarry` exits 3, as it does
in-process. `approval.*`, `secret.*`, `policy.*` and `workspace.add` are
never offered to agents or MCP clients. MCP tools: `core` (`connection.list`, `schema.describe`,
`query.run`, `query.explain`, `query.list`, the default) and `extra`
(`--tools all`; the `branch.*` actions and `connection.use_branch` are
there).

MCP over HTTP (`quarry daemon run --mcp-http [ADDR]`, loopback only,
default `127.0.0.1:7378`; Dispatcher's daemon has 7377) needs the bearer
token in `mcp-token` next to the socket (created 0600 on first start) and
refuses non-loopback `Origin`s. It keeps the daemon running (no idle
timeout unless `--idle-timeout` is given).
