//! The `breadcrumb` command: one binary for the CLI, the web board's server,
//! the MCP server for AI agents, and the git push gate.

use std::io::{self, IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use breadcrumb::hook;
use breadcrumb::note::Note;
use breadcrumb::ops::{self, NewNote, NoteView};
use breadcrumb::project::{self, Project};
use breadcrumb::store::Store;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "breadcrumb",
    version,
    about = "Notes for your future self that show up when they matter."
)]
struct Cli {
    /// Project folder (default: the current folder). Any folder inside a
    /// repository means that repository.
    #[arg(long, short = 'C', global = true, value_name = "DIR")]
    path: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Leave a note for this project
    Add {
        /// The note
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// Block `git push` until this note is done
        #[arg(long)]
        push: bool,
        /// Only on branches matching this pattern (e.g. `release/*`)
        #[arg(long, value_name = "PATTERN", conflicts_with = "this_branch")]
        branch: Option<String>,
        /// Only on the branch you're on now
        #[arg(long)]
        this_branch: bool,
        /// Pop up when a matching file is opened (e.g. `src/db/**`, `*.sql`)
        #[arg(long, value_name = "PATTERN")]
        file: Option<String>,
    },
    /// Show this project's notes (the default command)
    #[command(alias = "ls")]
    List {
        /// Include notes that are done
        #[arg(long, short)]
        all: bool,
        /// Show which notes fire for this file
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Tick notes off
    Done {
        #[arg(required = true)]
        ids: Vec<u64>,
    },
    /// Reopen a note you ticked off
    Undo { id: u64 },
    /// Change a note's text
    Edit {
        id: u64,
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Delete a note
    #[command(alias = "remove")]
    Rm { id: u64 },
    /// Delete every note that's done
    Clear,
    /// Every project with notes
    Projects,
    /// Run the web board and the API the editor extension talks to
    Serve {
        #[arg(long, default_value_t = breadcrumb_port())]
        port: u16,
        /// Open the board in your browser
        #[arg(long)]
        open: bool,
    },
    /// Speak MCP over stdin/stdout so AI agents can read and write notes
    Mcp,
    /// Manage the git pre-push hook (the push gate)
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    /// Used by the pre-push hook: fail if "before push" notes are open
    #[command(hide = true)]
    CheckPush,
}

#[derive(Subcommand)]
enum HookAction {
    /// Install the hook in this repository
    Install {
        /// Replace a pre-push hook that isn't Breadcrumb's
        #[arg(long)]
        force: bool,
    },
    /// Remove the hook (only if it's Breadcrumb's)
    Uninstall,
}

fn breadcrumb_port() -> u16 {
    std::env::var("BREADCRUMB_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(7713)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("breadcrumb: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let store = Store::open_default().map_err(|e| format!("can't open the data folder: {e}"))?;
    let here = cli.path.clone().unwrap_or_else(|| PathBuf::from("."));
    let locate = || project::locate(&here).map_err(|e| format!("{}: {e}", here.display()));
    let style = Style::detect();

    match cli.command.unwrap_or(Cmd::List {
        all: false,
        file: None,
        json: false,
    }) {
        Cmd::Add {
            text,
            push,
            branch,
            this_branch,
            file,
        } => {
            let p = locate()?;
            let branch = if this_branch {
                Some(
                    p.branch
                        .clone()
                        .ok_or("you're not on a branch (detached HEAD or not a git repo)")?,
                )
            } else {
                branch
            };
            let note = ops::add(
                &store,
                &p.root,
                NewNote {
                    text: text.join(" "),
                    branch,
                    file,
                    before_push: push,
                    source: None,
                },
            )?;
            println!("{} #{} {}", style.green("added"), note.id, note.text);
            let when = ops::describe_when(&note.when);
            if !when.is_empty() {
                println!("      {}", style.dim(&format!("[{when}]")));
            }
            if push
                && project::git_dir(&p.root.join(".git")).is_some()
                && !hook::is_installed(&p.root)
            {
                println!(
                    "      {}",
                    style.yellow(
                        "tip: run `breadcrumb hook install` so git enforces this before pushing"
                    )
                );
            }
        }
        Cmd::List { all, file, json } => {
            let p = locate()?;
            let rel = file
                .as_deref()
                .and_then(|f| project::relative_file(&p.root, f));
            let view = ops::view(&store, &p, rel.as_deref())?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&view).map_err(|e| e.to_string())?
                );
            } else {
                print_view(&view, all, &style);
            }
        }
        Cmd::Done { ids } => {
            let p = locate()?;
            for id in ids {
                let n = ops::set_done(&store, &p.root, id, true)?;
                println!("{} #{} {}", style.green("done"), n.id, style.dim(&n.text));
            }
        }
        Cmd::Undo { id } => {
            let n = ops::set_done(&store, &locate()?.root, id, false)?;
            println!("{} #{} {}", style.yellow("reopened"), n.id, n.text);
        }
        Cmd::Edit { id, text } => {
            let n = ops::edit(&store, &locate()?.root, id, &text.join(" "))?;
            println!("{} #{} {}", style.green("edited"), n.id, n.text);
        }
        Cmd::Rm { id } => {
            let n = ops::remove(&store, &locate()?.root, id)?;
            println!("{} #{} {}", style.red("deleted"), n.id, style.dim(&n.text));
        }
        Cmd::Clear => {
            let n = ops::clear_done(&store, &locate()?.root)?;
            println!("cleared {n} done note{}", if n == 1 { "" } else { "s" });
        }
        Cmd::Projects => {
            let all = store.projects().map_err(|e| e.to_string())?;
            if all.is_empty() {
                println!("No notes anywhere yet. Try: breadcrumb add \"remember this\"");
            }
            for p in all {
                println!("{:>3} open  {}", p.open_count(), p.root);
            }
        }
        Cmd::Serve { port, open } => {
            breadcrumb::server::run(store, port, open)?;
        }
        Cmd::Mcp => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            breadcrumb::mcp::serve_stdio(store, cli.path.unwrap_or(cwd))
                .map_err(|e| e.to_string())?;
        }
        Cmd::Hook { action } => {
            let p = locate()?;
            match action {
                HookAction::Install { force } => {
                    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                    let path = hook::install(&p.root, &exe, force)?;
                    println!("{} {}", style.green("installed"), path.display());
                    println!("git push now stops while a \"before push\" note is open.");
                }
                HookAction::Uninstall => match hook::uninstall(&p.root)? {
                    Some(path) => println!("removed {}", path.display()),
                    None => println!("no Breadcrumb hook here"),
                },
            }
        }
        Cmd::CheckPush => return check_push(&store, &locate()?, &style),
    }
    Ok(ExitCode::SUCCESS)
}

fn check_push(store: &Store, p: &Project, style: &Style) -> Result<ExitCode, String> {
    let mut input = String::new();
    if !io::stdin().is_terminal() {
        let _ = io::stdin().read_to_string(&mut input);
    }
    let branches = hook::pushed_branches(&input);
    if branches.is_empty() && !input.trim().is_empty() {
        // Git told us what's being pushed and it's no branch (only tags or
        // deletions): nothing here can be blocked by a note about code.
        return Ok(ExitCode::SUCCESS);
    }
    let blockers = hook::blockers(store, &p.root, &branches, p.branch.as_deref())?;
    if blockers.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    let what = if branches.is_empty() {
        p.branch.clone().unwrap_or_default()
    } else {
        branches.join(", ")
    };
    eprintln!(
        "{} {} still open before pushing {}:",
        style.yellow("breadcrumb:"),
        plural(blockers.len(), "note"),
        style.bold(&what)
    );
    for n in &blockers {
        eprintln!("  {} {}", style.dim(&format!("#{}", n.id)), n.text);
    }
    if ask_tty("Push anyway? [y/N] ") {
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!(
        "{}",
        style.dim(
            "Tick them off with `breadcrumb done <id>`, or skip once with `git push --no-verify`."
        )
    );
    Ok(ExitCode::FAILURE)
}

/// Asks on the terminal when there is one. Editor push buttons and CI have
/// no terminal, so they just get the refusal and the message.
fn ask_tty(question: &str) -> bool {
    if std::env::var_os("BREADCRUMB_NO_PROMPT").is_some() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        let Ok(tty) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
        else {
            return false;
        };
        let mut out = &tty;
        if out.write_all(question.as_bytes()).is_err() {
            return false;
        }
        let mut line = String::new();
        if BufReader::new(&tty).read_line(&mut line).is_err() {
            return false;
        }
        matches!(line.trim(), "y" | "Y" | "yes" | "YES")
    }
    #[cfg(not(unix))]
    {
        let _ = question;
        false
    }
}

fn print_view(view: &ops::View, all: bool, style: &Style) {
    let mut header = vec![style.bold(&view.name)];
    if let Some(b) = &view.branch {
        header.push(style.cyan(b));
    }
    header.push(format!("{} open", view.open));
    println!("{}", header.join(" · "));

    let shown: Vec<&NoteView> = view
        .notes
        .iter()
        .filter(|v| all || v.note.is_open())
        .collect();
    if shown.is_empty() {
        println!(
            "  {}",
            style.dim("nothing to remember. Add one: breadcrumb add \"…\"")
        );
        return;
    }
    for v in shown {
        println!("  {}", line_for(v, style));
    }
}

fn line_for(v: &NoteView, style: &Style) -> String {
    let n: &Note = &v.note;
    let mark = if !n.is_open() {
        style.green("✓")
    } else if v.fires {
        style.yellow("!")
    } else if v.relevant {
        "●".to_string()
    } else {
        style.dim("○")
    };
    let text = if n.is_open() && v.relevant {
        n.text.clone()
    } else {
        style.dim(&n.text)
    };
    let mut line = format!("{mark} {} {text}", style.dim(&format!("#{:<3}", n.id)));
    let when = ops::describe_when(&n.when);
    if !when.is_empty() {
        let tag = format!("[{when}]");
        line.push(' ');
        line.push_str(&if v.blocks_push {
            style.yellow(&tag)
        } else {
            style.dim(&tag)
        });
    }
    line
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// ANSI colours, only when writing to a terminal and `NO_COLOR` is unset.
struct Style(bool);

impl Style {
    fn detect() -> Style {
        Style(io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none())
    }
    fn paint(&self, code: &str, s: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
    fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    fn red(&self, s: &str) -> String {
        self.paint("31", s)
    }
    fn green(&self, s: &str) -> String {
        self.paint("32", s)
    }
    fn yellow(&self, s: &str) -> String {
        self.paint("33", s)
    }
    fn cyan(&self, s: &str) -> String {
        self.paint("36", s)
    }
}
