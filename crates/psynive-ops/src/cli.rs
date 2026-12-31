//! Command definitions shared by the binary, library and help renderer.
use clap::{
    Arg, ArgAction, ArgGroup, Command,
    error::{ContextKind, ContextValue, ErrorKind},
};
use std::fmt::Write;

pub(super) fn required<'a>(args: &'a clap::ArgMatches, name: &str) -> super::Result<&'a str> {
    args.get_one::<String>(name)
        .map(String::as_str)
        .ok_or_else(|| super::USAGE.into())
}

fn grouped_help(command: Command) -> Command {
    let mut template = String::from("{about}\n\n{usage-heading} {usage}\n\n");
    for (heading, names) in [
        ("Setup", &["ls", "create", "delete", "reset"][..]),
        (
            "Data & models",
            &["background", "note", "conversation", "models"],
        ),
        ("Learning", &["learn", "reflection"]),
        (
            "Inspection & maintenance",
            &["inspect", "admin", "finish-forgetting", "help"],
        ),
    ] {
        writeln!(template, "{heading}:").unwrap();
        for name in names {
            let about = command
                .find_subcommand(name)
                .expect("listed command")
                .get_about()
                .expect("command description");
            writeln!(template, "  {name:18} {about}").unwrap();
        }
        template.push('\n');
    }
    template.push_str("Options:\n{options}{after-help}");
    command.help_template(template)
}

fn option(name: &'static str, value: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .value_name(value)
        .help(help)
        .allow_hyphen_values(true)
        .value_parser(clap::builder::NonEmptyStringValueParser::new())
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}

fn home() -> Arg {
    option(
        "home",
        "DIR",
        "Use this data directory instead of PSYNIVE_HOME or ~/.psynive",
    )
}

fn partner() -> Arg {
    option("partner", "ID", "Partner ID").required(true)
}

fn json() -> Arg {
    flag("json", "Print one JSON value and disable prompts")
}

fn dry_run() -> Arg {
    flag("dry-run", "Preview the change without applying it")
}

fn persona(name: &'static str, about: &'static str) -> Command {
    Command::new(name)
        .about(about)
        .arg(option("persona", "ID", "Persona ID").required(true))
        .arg(home())
}

fn destructive(command: Command) -> Command {
    command.arg(dry_run()).arg(json()).arg(option(
        "confirm",
        "ID",
        "Confirm with the exact target ID without prompting",
    ))
}

fn manage(action: &'static str, about: &'static str) -> Command {
    destructive(persona(action, about)).arg(flag(
        "force",
        "Bypass busy and lease checks where possible. Confirmation is still required",
    ))
}

fn group(name: &'static str, about: &'static str) -> Command {
    Command::new(name).about(about).subcommand_required(true)
}

fn models() -> Command {
    let toggle = |name, about| {
        persona(name, about)
            .arg(
                Arg::new("section")
                    .required(true)
                    .value_parser(super::models::SECTIONS),
            )
            .arg(dry_run())
            .arg(json())
    };
    group("models", "Inspect and update model settings")
        .subcommand(persona("show", "Show models.json without resolving API keys").arg(json()))
        .subcommand(
            persona("set", "Validate and replace models.json")
                .arg(option("file", "FILE", "New models.json").required(true))
                .arg(dry_run())
                .arg(json()),
        )
        .subcommand(toggle("enable", "Enable a model"))
        .subcommand(toggle("disable", "Disable a model"))
}

fn learn() -> Command {
    persona("learn", "Run one learning stage or a full cycle")
        .arg(Arg::new("stage").required(true).value_parser([
            "reflection",
            "consolidation",
            "vector",
            "knowledge",
            "run",
        ]))
        .arg(
            partner()
                .required(false)
                .help("Required for vector and knowledge, optional for run"),
        )
        .arg(option("max-steps", "N", "Limit learning steps"))
        .arg(option(
            "deadline-secs",
            "SECONDS",
            "Set the time budget for run",
        ))
        .arg(option("wait-in-use", "SECONDS", "Wait for a busy persona"))
        .arg(option(
            "retry-api",
            "N",
            "Retry API failures in reflection, consolidation or run",
        ))
        .arg(option(
            "max-calls-24h",
            "N",
            "Limit model calls in the last 24 hours for reflection, consolidation or run",
        ))
}

fn admin() -> Command {
    let change = |name, about| {
        persona(name, about)
            .arg(Arg::new("operation").required(true).value_parser([
                "delete-belief",
                "remove-support",
                "remove-counter",
                "remove-replacement",
                "remove-exception",
                "remove-value-evidence",
                "reset-value",
            ]))
            .arg(
                Arg::new("id")
                    .required(true)
                    .allow_hyphen_values(true)
                    .help("Belief or value ID"),
            )
            .arg(Arg::new("trace_id").help("Required for support, counter and value evidence"))
    };
    let direction_write = |name, about| {
        persona(name, about).arg(
            option(
                "version",
                "N",
                "Require the state version from direction show",
            )
            .value_parser(clap::value_parser!(u64)),
        )
    };
    let direction = group(
        "direction",
        "Manage guidance for replies and ordinary consolidation",
    )
    .subcommand(persona(
        "show",
        "Show the effective direction and state version as JSON",
    ))
    .subcommand(
        direction_write("set", "Override the learning direction")
            .arg(
                Arg::new("text")
                    .value_name("TEXT")
                    .help("Up to 2,000 Unicode characters"),
            )
            .arg(option(
                "file",
                "PATH",
                "Read UTF-8 text, removing one final LF or CRLF",
            ))
            .group(
                ArgGroup::new("statement")
                    .args(["text", "file"])
                    .required(true),
            ),
    )
    .subcommand(direction_write(
        "clear",
        "Disable guidance, including the seed direction",
    ))
    .subcommand(direction_write(
        "reset",
        "Resume following the seed direction",
    ));
    group("admin", "Manage beliefs, values and learning direction")
        .subcommand(direction)
        .subcommand(persona("ls", "List beliefs and values").arg(partner()))
        .subcommand(change(
            "preview",
            "Preview a change and print the apply command",
        ))
        .subcommand(
            change("apply", "Apply a previewed change").arg(
                option(
                    "version",
                    "N@UUID",
                    "State version and generation from the preview",
                )
                .required(true),
            ),
        )
}

pub(super) fn root() -> Command {
    Command::new("psynive-ops")
        .about("Manage local Psynive personas, data and learning.")
        .version(env!("CARGO_PKG_VERSION"))
        .disable_help_subcommand(true)
        .subcommand_required(true)
        .defer(grouped_help)
        .after_help("Run psynive-ops help <command> for details.\nFor values starting with --, use --partner=<id>, --text=<text> or --query=<text>.")
        .subcommand(Command::new("ls").about("List personas and report damaged entries").arg(home()).arg(json()))
        .subcommand(persona("create", "Create a persona from a seed file or an existing persona")
            .group(ArgGroup::new("source").args(["seed", "from"]).required(true))
            .arg(option("seed", "FILE", "Seed JSON file"))
            .arg(option("from", "ID", "Use the seed and global backgrounds of a persona in this home")
                .conflicts_with("backgrounds"))
            .arg(option("backgrounds", "FILE", "Initial backgrounds JSON file (with --seed only)"))
            .arg(option("models", "FILE", "Initial models.json")))
        .subcommand(manage("delete", "Remove a persona or its symlink"))
        .subcommand(manage("reset", "Reset a persona and keep its seed and model settings")
            .arg(flag("drop-backgrounds", "Erase backgrounds too")))
        .subcommand(group("background", "Manage global and partner backgrounds")
            .subcommand(persona("add", "Record backgrounds from a JSON file")
                .arg(option("backgrounds", "FILE", "Backgrounds JSON file").required(true)))
            .subcommand(persona("ls", "List background IDs and excerpts").arg(partner().required(false)).arg(json()))
            .subcommand(destructive(persona("delete", "Delete one background")
                .arg(option("id", "INPUT_ID", "Input ID from background ls").required(true)))))
        .subcommand(group("note", "Record partner notes")
            .subcommand(persona("add", "Record a note").arg(partner())
                .arg(option("text", "TEXT", "Note text").required(true))
                .arg(option("at", "RFC3339", "Time of the note"))))
        .subcommand(group("conversation", "Import conversations")
            .subcommand(persona("import", "Import conversation messages")
                .arg(option("file", "FILE", "Conversations JSON file").required(true))))
        .subcommand(models())
        .subcommand(learn())
        .subcommand(group("reflection", "Inspect and clear reflection failures")
            .subcommand(persona("status", "Show pending traces, failures and active lease").arg(json()))
            .subcommand(persona("clear", "Clear reflection failures for a partner").arg(partner())))
        .subcommand(group("inspect", "Inspect persona state and history")
            .subcommand(persona("state", "Show beliefs, state version and event count with learning direction").arg(partner()))
            .subcommand(persona("context", "Show context for a partner").arg(partner())
                .arg(option("query", "TEXT", "Search query")))
            .subcommand(persona("calls", "List model calls"))
            .subcommand(persona("history", "List changes to the persona"))
            .subcommand(persona("traces", "List experience traces").arg(partner())))
        .subcommand(admin())
        .subcommand(persona("finish-forgetting", "Finish removing forgotten original texts"))
        .subcommand(Command::new("help").about("Show help for a command")
            .arg(Arg::new("command").num_args(0..)))
}

#[derive(Clone, Copy)]
pub(super) enum Diagnostics {
    Library,
    Cli,
}

impl Diagnostics {
    fn invalid(
        self,
        args: &[String],
        kind: ErrorKind,
        reported: Option<&str>,
    ) -> Box<dyn std::error::Error> {
        // The public iterator APIs have a stable usage error contract.
        if matches!(self, Self::Library) {
            return super::USAGE.into();
        }

        // Clap contexts can contain arbitrary input. Render only names from the schema.
        let root = root();
        let mut topic = &root;
        let mut help = String::from("psynive-ops help");
        let skip_help = usize::from(args.first().is_some_and(|name| name == "help"));
        for word in &args[skip_help..] {
            let Some(child) = topic.find_subcommand(word) else {
                break;
            };
            topic = child;
            write!(help, " {}", topic.get_name()).unwrap();
        }
        let label = reported.and_then(|reported| {
            let name = reported.split_ascii_whitespace().next()?;
            topic.get_arguments().find_map(|arg| {
                let defined = match arg.get_long() {
                    Some(long) => format!("--{long}"),
                    None => format!("<{}>", arg.get_id()),
                };
                (defined == name).then_some(defined)
            })
        });
        let reason = match (kind, label) {
            (ErrorKind::MissingRequiredArgument, Some(name)) if name.starts_with("--") => {
                format!("Missing required option: {name}.")
            }
            (ErrorKind::MissingRequiredArgument, Some(name)) => {
                format!("Missing required argument: {name}.")
            }
            (ErrorKind::MissingRequiredArgument | ErrorKind::ArgumentConflict, label)
                if topic
                    .get_groups()
                    .any(|group| group.get_id() == "statement")
                    && !matches!(label.as_deref(), Some("--persona" | "--home" | "--version")) =>
            {
                "Specify either TEXT or --file.".into()
            }
            (ErrorKind::MissingRequiredArgument, None) if topic.get_name() == "create" => {
                "Specify either --seed or --from.".into()
            }
            (ErrorKind::MissingRequiredArgument, None) => "Missing a required argument.".into(),
            (ErrorKind::MissingSubcommand, _) => "Choose a command.".into(),
            (ErrorKind::InvalidSubcommand, _) => "Unknown command.".into(),
            (ErrorKind::ArgumentConflict, _)
                if topic.get_name() == "create"
                    && args.iter().any(|arg| arg == "--from")
                    && args
                        .iter()
                        .any(|arg| matches!(arg.as_str(), "--seed" | "--backgrounds")) =>
            {
                "--from cannot be combined with --seed or --backgrounds.".into()
            }
            (ErrorKind::ArgumentConflict, Some(name)) => format!("Use {name} only once."),
            (ErrorKind::InvalidValue | ErrorKind::ValueValidation, Some(name)) => {
                format!("Provide a valid value for {name}.")
            }
            (ErrorKind::UnknownArgument, _) => {
                "Unexpected argument. Check the available options.".into()
            }
            _ => "Check the arguments for this command.".into(),
        };
        format!("{reason} Run {help}.").into()
    }
}

/// Render help into the caller's writer. Library users must never exit the process.
pub(super) fn parse(
    args: &[String],
    out: &mut dyn std::io::Write,
    diagnostics: Diagnostics,
) -> super::Result<Option<(String, clap::ArgMatches)>> {
    use super::USAGE;

    // Preserve the three explicit escapes and reject missing values even when
    // followed by --help. Single-dash text and paths remain ordinary values.
    for (index, token) in args.iter().enumerate() {
        // Admin operations accept value IDs such as "--quality" verbatim.
        if !token.starts_with("--")
            || (args.first().is_some_and(|s| s == "admin")
                && index > 0
                && matches!(
                    args[index - 1].as_str(),
                    "reset-value" | "remove-value-evidence"
                ))
        {
            continue;
        }
        if token == "--" {
            return Err(diagnostics.invalid(args, ErrorKind::UnknownArgument, None));
        }
        if let Some((name, value)) = token.split_once('=') {
            if !matches!(name, "--partner" | "--query" | "--text") || value.is_empty() {
                return Err(diagnostics.invalid(args, ErrorKind::InvalidValue, Some(name)));
            }
        } else if index > 0
            && !matches!(
                token.as_str(),
                "--json" | "--force" | "--dry-run" | "--drop-backgrounds" | "--help"
            )
            && args
                .get(index + 1)
                .is_some_and(|next| next.starts_with("--"))
        {
            return Err(diagnostics.invalid(args, ErrorKind::InvalidValue, Some(token)));
        }
    }

    let mut root = root();
    let mut matches = match root.try_get_matches_from_mut(
        std::iter::once("psynive-ops").chain(args.iter().map(String::as_str)),
    ) {
        Ok(matches) => matches,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            write!(out, "{error}")?;
            return Ok(None);
        }
        Err(error) => {
            let argument = match error.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(name)) => Some(name.as_str()),
                Some(ContextValue::Strings(names)) => names.first().map(String::as_str),
                _ => None,
            };
            return Err(diagnostics.invalid(args, error.kind(), argument));
        }
    };
    let (name, matches) = matches.remove_subcommand().ok_or(USAGE)?;
    if name != "help" {
        return Ok(Some((name, matches)));
    }
    root.build();
    let mut topic = &mut root;
    for name in matches.get_many::<String>("command").into_iter().flatten() {
        topic = topic
            .find_subcommand_mut(name)
            .ok_or_else(|| diagnostics.invalid(args, ErrorKind::InvalidSubcommand, None))?;
    }
    write!(out, "{}", topic.render_help())?;
    Ok(None)
}
