//! `cli.json`: an app's command tree, as the CLI reference pages read it.
//! [`cli_tree`] (feature `cli-tree`) walks a clap command into it.

use serde::{Deserialize, Serialize};

/// One command and its subcommands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCommand {
    pub name: String,
    /// The command line that runs it, from the program (`notes daemon start`).
    pub path: String,
    pub about: Option<String>,
    pub long_about: Option<String>,
    pub after_help: Option<String>,
    pub args: Vec<CliArg>,
    pub subcommands: Vec<CliCommand>,
}

/// One argument or option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliArg {
    pub id: String,
    pub long: Option<String>,
    pub short: Option<String>,
    pub positional: bool,
    pub required: bool,
    pub global: bool,
    pub takes_value: bool,
    pub multiple: bool,
    pub value_names: Vec<String>,
    pub help: Option<String>,
    pub long_help: Option<String>,
    pub defaults: Vec<String>,
    pub possible_values: Vec<PossibleValue>,
    pub env: Option<String>,
}

/// One of an argument's possible values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PossibleValue {
    pub name: String,
    pub help: Option<String>,
}

/// The clap command tree, not built, so global options appear once (on the
/// root) and clap's own `--help`/`--version` are left out. Hidden commands
/// and arguments are skipped, except the root's hidden global options (an
/// app that hides them per command lists them once at the top). The
/// version is left out too, so a release doesn't change the export.
#[cfg(feature = "cli-tree")]
pub fn cli_tree(cmd: &clap::Command) -> CliCommand {
    command(cmd, &[])
}

#[cfg(feature = "cli-tree")]
fn command(cmd: &clap::Command, parents: &[&str]) -> CliCommand {
    let mut path: Vec<&str> = parents.to_vec();
    path.push(cmd.get_name());
    let args = cmd
        .get_arguments()
        .filter(|a| !a.is_hide_set() || (parents.is_empty() && a.is_global_set()))
        .map(arg)
        .collect();
    let subcommands = cmd
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
        .map(|c| command(c, &path))
        .collect();
    CliCommand {
        name: cmd.get_name().to_owned(),
        path: path.join(" "),
        about: cmd.get_about().map(|s| s.to_string()),
        long_about: cmd.get_long_about().map(|s| s.to_string()),
        after_help: cmd
            .get_after_long_help()
            .or_else(|| cmd.get_after_help())
            .map(|s| s.to_string()),
        args,
        subcommands,
    }
}

#[cfg(feature = "cli-tree")]
fn arg(a: &clap::Arg) -> CliArg {
    // The command isn't built, so `num_args` is unset; the action says
    // whether the arg takes a value. Flags get no value names or possible
    // values (clap's derive gives them `true`/`false` ones).
    let action = a.get_action();
    let takes_value = action.takes_values();
    let value_names = if takes_value {
        a.get_value_names()
            .map(|names| names.iter().map(|n| n.to_string()).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let possible_values = if takes_value {
        a.get_possible_values()
            .iter()
            .filter(|p| !p.is_hide_set())
            .map(|p| PossibleValue {
                name: p.get_name().to_owned(),
                help: p.get_help().map(|s| s.to_string()),
            })
            .collect()
    } else {
        Vec::new()
    };
    CliArg {
        id: a.get_id().as_str().to_owned(),
        long: a.get_long().map(str::to_owned),
        short: a.get_short().map(String::from),
        positional: a.is_positional(),
        required: a.is_required_set(),
        global: a.is_global_set(),
        takes_value,
        multiple: matches!(action, clap::ArgAction::Append | clap::ArgAction::Count),
        value_names,
        help: a.get_help().map(|s| s.to_string()),
        long_help: a.get_long_help().map(|s| s.to_string()),
        defaults: a
            .get_default_values()
            .iter()
            .map(|v| v.to_string_lossy().into_owned())
            .collect(),
        possible_values,
        env: a.get_env().map(|e| e.to_string_lossy().into_owned()),
    }
}
