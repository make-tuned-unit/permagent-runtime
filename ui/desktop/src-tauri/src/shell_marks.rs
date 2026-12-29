//! What the shell says it ran.
//!
//! Only the shell knows which line was a command. Keys go to whatever reads the
//! terminal: the shell, the program it runs, or a hidden password prompt. So zsh
//! says it itself. The hooks in `ZSH_INIT` print a mark around every command,
//! with the line as `preexec` got it, and `ShellMarks` reads the marks out of the
//! output. Text typed anywhere else cannot become a command.
//!
//! A line that the shell accepted can still be a password, typed at the prompt by
//! mistake. So the mark holds its text only when zsh knows the first word as a
//! command. Of every other line it tells only that it ran, where, and how it ended.
//!
//! The marks are `OSC 133` sequences, which a terminal does not show. BEL ends
//! them, and neither text in them holds a control character:
//!
//! ```text
//! ESC ] 133 ; C ; <token> ; <folder> US <first line or nothing> BEL   a command starts
//! ESC ] 133 ; D ; <token> ; <exit status> BEL                         before every prompt
//! ```
//!
//! Any program can print such a sequence, so a mark counts only with the token,
//! which is random for every PTY. The token keeps out text that is only displayed
//! and the marks of other shell integrations. It does not keep out a program that
//! runs as the user: what their own startup files start can see it.
//!
//! Only zsh gets the hooks. bash, fish, and a shell inside `ssh` or tmux report
//! nothing.

use std::ops::Range;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::json;

/// Brings the token into the shell. `ZSH_INIT` moves it into a variable of its own,
/// so that no command inherits it.
pub const TOKEN_ENV: &str = "PERMAGENT_SHELL_TOKEN";

/// Brings `ZSH_INIT` into the shell.
pub const INIT_ENV: &str = "PERMAGENT_SHELL_INIT";

/// Typed into a new zsh to run `ZSH_INIT`.
///
/// - The script itself is not typed. The terminal would show it, and until zsh reads,
///   macOS drops what a line has beyond MAX_CANON (1,024) bytes.
/// - The leading space keeps the line out of the history (HIST_IGNORE_SPACE).
/// - A startup file may have put another shell in the place of zsh, such as bash or
///   fish (from version 3, for `&&`). The line does nothing there, nor where the
///   variable is missing, as in a tmux whose server was started earlier.
pub const ZSH_FIRST_LINE: &str = " [ -n \"$ZSH_VERSION\" ] && eval \"$PERMAGENT_SHELL_INIT\"\n";

/// Sets up the hooks.
///
/// The comments stand between the parts and not in them: zsh promises `#` comments to
/// an interactive shell only with INTERACTIVE_COMMENTS set.
pub const ZSH_INIT: &str = concat!(
    // So that no command inherits either variable.
    r#"
__permagent_token=$PERMAGENT_SHELL_TOKEN
typeset +x __permagent_token
unset PERMAGENT_SHELL_TOKEN PERMAGENT_SHELL_INIT
autoload -Uz add-zsh-hook 2>/dev/null
"#,
    // Stays the first `precmd` hook: `$?` is the command's own there.
    r#"
__permagent_osc133d() {
  printf '\e]133;D;%s;%s\a' "$__permagent_token" "$?"
}
add-zsh-hook precmd __permagent_osc133d
"#,
    // Only the first line of a command is printed. A here-document may hold a whole
    // secrets file.
    //
    // It is printed only when `whence` knows its first word: an alias, a function, a
    // builtin, a reserved word, or an executable file. Anything else may be a mistyped
    // password, also when it runs without an error (`a=b`, `a&`).
    //
    // `whence` only looks the word up. Nothing runs, and nothing but a leading `~/` is
    // expanded. The braces keep every message of the check off the screen.
    //
    // Two words that `whence` knows do not count: one that begins with `[`, and one with
    // the ending of a suffix alias (`alias -s md=…`), which any text can have.
    r#"
__permagent_osc133c() {
  emulate -L zsh
  local line=${1%%$'\n'*} word
  local -a words
  line=${line[1,1000]}
  {
    words=(${(z)line})
    word=$words[1]
    [[ $word = '~/'* ]] && word=$HOME${word[2,-1]}
    [[ $word != \[* && -z ${saliases[${word:e}]} ]] &&
      builtin whence -- "$word" || line=
  } &>/dev/null
  printf '\e]133;C;%s;%s\x1f%s\a' "$__permagent_token" \
    "${PWD//[[:cntrl:]]}" "${line//[[:cntrl:]]}"
}
add-zsh-hook preexec __permagent_osc133c
"#,
    // Reports the folder to the panel. macOS sets such a hook up only for Apple_Terminal.
    r#"
__permagent_osc7() {
  printf '\e]7;file://%s%s\a' "${HOST}" "${PWD}"
}
add-zsh-hook precmd __permagent_osc7
"#,
    // Takes the typed line off the screen.
    "\nclear\n",
);

/// The exit status when a command was not found. Nothing at all is reported then: a
/// password typed at the prompt by mistake, after `sudo` gave up, often ends like
/// that. This also catches lines of which only the first word is a command, which
/// the check in `ZSH_INIT` lets through.
///
/// A line that ran for longer than `REPORT_RUNNING_AFTER` is the exception (`sleep 3;
/// nonexistent`, or a program that itself ends with this status). Its start has been
/// reported, text and all. Silence would hide nothing any more, and for whoever reads
/// the reports the line would never end.
pub const COMMAND_NOT_FOUND: i32 = 127;

const MARK: &str = "\u{1b}]133;";

/// Our longest mark: a path of 1,024 bytes and 1,000 characters of text come to
/// about 5 KiB. What grows beyond this, not counting the BEL, is not one of ours.
const MAX_MARK_BYTES: usize = 8 * 1024;

/// How long a command runs before the daemon hears that it started. A shorter one
/// is reported once, when it ends.
pub const REPORT_RUNNING_AFTER: Duration = Duration::from_secs(2);

/// A line the shell accepted.
#[derive(Clone, Debug)]
pub struct ShellCommand {
    /// 0 for the first command of the PTY.
    pub number: u64,
    /// Its first line, or `None` when zsh does not know it as a command.
    pub text: Option<String>,
    /// The folder it started in.
    pub folder: String,
    /// Stream position at which its output starts.
    pub start: u64,
    pub started_at: Instant,
}

#[derive(Debug)]
pub enum CommandEvent {
    Started(ShellCommand),
    Ended {
        command: ShellCommand,
        /// Stream position at which its output ends: where the mark begins.
        end: u64,
        exit_code: i32,
        duration: Duration,
    },
}

/// Finds the marks in the output of one PTY and knows the command that runs. It
/// only reads: the output goes on to the panel as it is.
pub struct ShellMarks {
    token: String,
    /// The beginning of a mark whose end has not arrived yet.
    unfinished: String,
    next_number: u64,
    running: Option<ShellCommand>,
}

impl ShellMarks {
    pub fn new(token: String) -> Self {
        Self {
            token,
            unfinished: String::new(),
            next_number: 0,
            running: None,
        }
    }

    /// Reads the next chunk of output. `end` is the stream position after it.
    pub fn feed(&mut self, data: &str, end: u64) -> Vec<CommandEvent> {
        let mut text = std::mem::take(&mut self.unfinished);
        text.push_str(data);
        let mut events = Vec::new();
        let mut at = 0;
        while let Some(escape) = text[at..].find('\u{1b}') {
            at += escape;
            let rest = &text[at..];
            let Some(body) = rest.strip_prefix(MARK) else {
                if MARK.starts_with(rest) {
                    self.unfinished = rest.to_string();
                    break;
                }
                at += 1;
                continue;
            };
            let Some(stop) = body.find(['\u{7}', '\u{1b}']) else {
                if rest.len() <= MAX_MARK_BYTES {
                    self.unfinished = rest.to_string();
                } else {
                    self.forget_at_damaged_end(body);
                }
                break;
            };
            let begin = at;
            at += MARK.len() + stop;
            let mut event = None;
            // No mark of ours holds an escape. One here means that this mark was
            // cut off, and it may itself begin the next one.
            if text[at..].starts_with('\u{7}') {
                at += 1;
                // The limit from above, so that the chunks a mark arrives in do not
                // decide whether it counts.
                if MARK.len() + stop <= MAX_MARK_BYTES {
                    let position = |at: usize| end.saturating_sub((text.len() - at) as u64);
                    event = self.read(&body[..stop], position(begin)..position(at));
                }
            }
            if event.is_none() {
                self.forget_at_damaged_end(&body[..stop]);
            }
            events.extend(event);
        }
        events
    }

    /// For a mark that told nothing, such as one that another program wrote into. If it
    /// was to end the running command, that command is forgotten and not reported.
    /// Otherwise the mark of the next prompt would end it, and what was typed at this
    /// prompt, perhaps a password by mistake, would count as its output.
    fn forget_at_damaged_end(&mut self, body: &str) {
        let token = self.token.as_str();
        if body
            .strip_prefix("D;")
            .is_some_and(|rest| rest.starts_with(token))
        {
            self.running = None;
        }
    }

    /// Reads what a mark holds. `position` is where the mark stands in the stream.
    fn read(&mut self, body: &str, position: Range<u64>) -> Option<CommandEvent> {
        let mut fields = body.splitn(3, ';');
        let (kind, token, value) = (fields.next()?, fields.next()?, fields.next()?);
        if token != self.token {
            return None;
        }
        match kind {
            "C" => {
                let (folder, line) = value.split_once('\u{1f}')?;
                let text = without_controls(line).trim().to_string();
                let command = ShellCommand {
                    number: self.next_number,
                    text: Some(text).filter(|text| !text.is_empty()),
                    folder: without_controls(folder),
                    start: position.end,
                    started_at: Instant::now(),
                };
                self.next_number += 1;
                // Also forgets a command whose end never came: how it ended is
                // not known, so it is not reported.
                self.running = Some(command.clone());
                Some(CommandEvent::Started(command))
            }
            "D" => {
                let exit_code: i32 = value.parse().ok()?;
                // Every prompt prints this mark, also when nothing ran.
                let command = self.running.take()?;
                Some(CommandEvent::Ended {
                    duration: command.started_at.elapsed(),
                    command,
                    end: position.start,
                    exit_code,
                })
            }
            _ => None,
        }
    }
}

/// zsh removes them too, but knows only ASCII ones in a locale without UTF-8.
fn without_controls(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// Reports the commands of one PTY to the daemon. On its own thread, because the
/// PTY reader must never wait for a request. One for each PTY and not for each
/// panel, because two panels can show the same one.
pub fn spawn_reporter() -> mpsc::Sender<CommandEvent> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        report_commands(&rx, REPORT_RUNNING_AFTER, |event_type, payload| {
            let send = crate::activity::send_activity(
                event_type.to_string(),
                "terminal".to_string(),
                payload,
                None,
                None,
            );
            if let Err(e) = tauri::async_runtime::block_on(send) {
                eprintln!("[permagent-app] {event_type} not delivered: {e}");
            }
        });
    });
    tx
}

/// Decides what the daemon hears, until the PTY's reader is gone.
fn report_commands(
    events: &mpsc::Receiver<CommandEvent>,
    running_after: Duration,
    mut report: impl FnMut(&str, serde_json::Value),
) {
    // The number of the last command that was reported when it started.
    let mut reported = None;
    let mut next = events.recv().ok();
    while let Some(event) = next {
        next = match event {
            CommandEvent::Started(command) => {
                let wait = running_after.saturating_sub(command.started_at.elapsed());
                match events.recv_timeout(wait) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        reported = Some(command.number);
                        report(
                            "terminal_command_started",
                            json!({
                                "command": command.text,
                                "working_directory": command.folder,
                            }),
                        );
                        events.recv().ok()
                    }
                    other => other.ok(),
                }
            }
            CommandEvent::Ended {
                command,
                exit_code,
                duration,
                ..
            } => {
                if exit_code != COMMAND_NOT_FOUND || reported == Some(command.number) {
                    report(
                        "terminal_command_completed",
                        json!({
                            "command": command.text,
                            "exit_code": exit_code,
                            "working_directory": command.folder,
                            "duration_ms": duration.as_millis() as u64,
                        }),
                    );
                }
                events.recv().ok()
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::decode_pty_chunk;

    const TOKEN: &str = "0f1e2d3c";

    fn starts(folder: &str, line: &str) -> String {
        format!("\u{1b}]133;C;{TOKEN};{folder}\u{1f}{line}\u{7}")
    }

    fn ends(exit_code: i32) -> String {
        format!("\u{1b}]133;D;{TOKEN};{exit_code}\u{7}")
    }

    /// Reads the chunks the way the PTY reader thread does.
    fn read(chunks: &[&[u8]]) -> Vec<CommandEvent> {
        let mut marks = ShellMarks::new(TOKEN.to_string());
        let (mut carry, mut end, mut events) = (Vec::new(), 0, Vec::new());
        for chunk in chunks {
            let data = decode_pty_chunk(&mut carry, chunk, false);
            end += data.len() as u64;
            events.extend(marks.feed(&data, end));
        }
        events
    }

    /// The events without their times: `<number> <folder> @<start> <text>`, with a
    /// `?` for no text, and `<number> ended <exit status> @<end>`.
    fn plain(events: &[CommandEvent]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                CommandEvent::Started(c) => {
                    let text = c.text.as_deref().unwrap_or("?");
                    format!("{} {} @{} {text}", c.number, c.folder, c.start)
                }
                CommandEvent::Ended {
                    command,
                    end,
                    exit_code,
                    ..
                } => format!("{} ended {exit_code} @{end}", command.number),
            })
            .collect()
    }

    #[test]
    fn a_mark_split_at_any_byte_is_read_once() {
        let line = "cd zwölf; echo 🎉";
        let before = format!("% {line}\r\n{}", starts("/tmp/a;b ü", line));
        let output = "zwölf 🎉\r\n";
        let stream = format!("{before}{output}{}% ", ends(0));
        // Between the two positions stands the output and nothing of the marks.
        let expected = [
            format!("0 /tmp/a;b ü @{} {line}", before.len()),
            format!("0 ended 0 @{}", before.len() + output.len()),
        ];
        for cut in 0..=stream.len() {
            let (left, right) = stream.as_bytes().split_at(cut);
            assert_eq!(
                plain(&read(&[left, right])),
                expected,
                "split at byte {cut}"
            );
        }
        let single: Vec<&[u8]> = stream.as_bytes().chunks(1).collect();
        assert_eq!(plain(&read(&single)), expected);
    }

    #[test]
    fn a_mark_without_our_token_neither_starts_nor_ends_a_command() {
        let start = starts("/w", "cat build.log");
        let stream = [
            start.as_str(),
            // Another shell integration, or a log that kept its marks.
            "\u{1b}]133;C\u{7}\u{1b}]133;D\u{7}\u{1b}]133;D;0\u{7}",
            "\u{1b}]133;D;;0\u{7}\u{1b}]133;D;0f1e2d3;0\u{7}",
            "\u{1b}]133;C;0f1e2d3;/w\u{1f}forged\u{7}",
            &ends(3),
        ]
        .concat();
        assert_eq!(
            plain(&read(&[stream.as_bytes()])),
            [
                format!("0 /w @{} cat build.log", start.len()),
                format!("0 ended 3 @{}", stream.len() - ends(3).len()),
            ]
        );
    }

    #[test]
    fn a_prompt_after_which_nothing_ran_reports_nothing() {
        let start = starts("/w", "ls");
        let stream = format!("{}{}{start}", ends(0), ends(130));
        assert_eq!(
            plain(&read(&[stream.as_bytes()])),
            [format!("0 /w @{} ls", stream.len())]
        );
    }

    #[test]
    fn a_command_whose_end_never_came_is_replaced_by_the_next() {
        let first = starts("/w", "exec zsh");
        let second = format!("{first}{}", starts("/w", "ls"));
        let stream = format!("{second}{}{}", ends(0), ends(0));
        assert_eq!(
            plain(&read(&[stream.as_bytes()])),
            [
                format!("0 /w @{} exec zsh", first.len()),
                format!("1 /w @{} ls", second.len()),
                format!("1 ended 0 @{}", second.len()),
            ]
        );
    }

    #[test]
    fn a_damaged_end_mark_makes_its_command_forgotten() {
        let start = starts("/w", "claude");
        let next = starts("/w", "ls");
        let stream = |mark: &str| format!("{start}output\r\n{mark}% S3cret\r\n{}{next}", ends(0));
        for damaged in [
            // Another program's colour change in the middle, or some text.
            format!("\u{1b}]133;D;{TOKEN};\u{1b}[0m0\u{7}"),
            format!("\u{1b}]133;D;{TOKEN}\u{1b}[0m;0\u{7}"),
            format!("\u{1b}]133;D;{TOKEN};text0\u{7}"),
            format!("\u{1b}]133;D;{TOKEN};{}0\u{7}", "x".repeat(MAX_MARK_BYTES)),
        ] {
            let stream = stream(&damaged);
            let expected = [
                format!("0 /w @{} claude", start.len()),
                format!("1 /w @{} ls", stream.len()),
            ];
            // The third cut stands just before the end of the damaged mark.
            let end = stream.find(&damaged).unwrap() + damaged.len() - 1;
            for cut in [0, start.len() + 20, end, stream.len()] {
                let (left, right) = stream.as_bytes().split_at(cut);
                assert_eq!(plain(&read(&[left, right])), expected, "{damaged:?}");
            }
        }
        // One without our token is no end of ours, damaged or not.
        let events = read(&[stream("\u{1b}]133;D;0f1e2d3;\u{1b}[0m0\u{7}").as_bytes()]);
        assert_eq!(events.len(), 3, "{events:?}");
    }

    #[test]
    fn a_command_without_text_is_a_command_too() {
        let unknown = starts("/w", "");
        let stream = format!("{unknown}{}{}", ends(1), starts("/w", "ls"));
        assert_eq!(
            plain(&read(&[stream.as_bytes()])),
            [
                format!("0 /w @{} ?", unknown.len()),
                format!("0 ended 1 @{}", unknown.len()),
                format!("1 /w @{} ls", stream.len()),
            ]
        );
    }

    #[test]
    fn an_endless_or_cut_off_mark_hides_no_later_one() {
        let mut marks = ShellMarks::new(TOKEN.to_string());
        let mut end = 0;
        let mut feed = |marks: &mut ShellMarks, data: &str| {
            end += data.len() as u64;
            marks.feed(data, end)
        };
        feed(&mut marks, &format!("\u{1b}]133;C;{TOKEN};/w\u{1f}"));
        for _ in 0..100 {
            assert!(feed(&mut marks, &"x".repeat(1000)).is_empty());
            assert!(marks.unfinished.len() <= MAX_MARK_BYTES);
        }
        // Without a BEL of its own, the next mark's escape ends it.
        feed(&mut marks, &format!("\u{1b}]133;C;{TOKEN};/w\u{1f}half"));
        let events = feed(&mut marks, &starts("/w", "ls"));
        assert_eq!(plain(&events), [format!("0 /w @{end} ls")]);
    }

    #[test]
    fn a_mark_that_is_too_long_is_refused_however_it_arrives() {
        let mark = |text: usize| starts("/w", &"x".repeat(text));
        // The limit does not count the BEL.
        let longest = MAX_MARK_BYTES + 1 - mark(0).len();
        for (text, commands) in [(longest, 1), (longest + 1, 0)] {
            let mark = mark(text);
            // In one chunk, cut in the middle, and with the BEL alone at the end.
            for cut in [0, mark.len() / 2, mark.len() - 1] {
                let (left, right) = mark.as_bytes().split_at(cut);
                let read = read(&[left, right]).len();
                assert_eq!(read, commands, "{text} characters, split at {cut}");
            }
        }
    }

    fn command(text: &str) -> ShellCommand {
        ShellCommand {
            number: 0,
            text: Some(text.to_string()),
            folder: "/w".to_string(),
            start: 0,
            started_at: Instant::now(),
        }
    }

    fn ended(command: &ShellCommand, exit_code: i32) -> CommandEvent {
        CommandEvent::Ended {
            command: command.clone(),
            end: 0,
            exit_code,
            duration: Duration::from_millis(1500),
        }
    }

    /// What the daemon hears when all of these are waiting to be reported.
    fn reported(events: Vec<CommandEvent>) -> Vec<(String, serde_json::Value)> {
        let (tx, rx) = mpsc::channel();
        for event in events {
            tx.send(event).unwrap();
        }
        drop(tx);
        let mut heard = Vec::new();
        report_commands(&rx, Duration::from_secs(60), |event_type, payload| {
            heard.push((event_type.to_string(), payload));
        });
        heard
    }

    #[test]
    fn a_short_command_is_reported_once_and_one_that_was_not_found_never() {
        let (ls, typo) = (command("ls"), command("time flies"));
        let unknown = ShellCommand {
            text: None,
            ..command("")
        };
        let completed = |text: Option<&str>| {
            (
                "terminal_command_completed".to_string(),
                json!({
                    "command": text,
                    "exit_code": 1,
                    "working_directory": "/w",
                    "duration_ms": 1500,
                }),
            )
        };
        assert_eq!(
            reported(vec![
                CommandEvent::Started(typo.clone()),
                ended(&typo, COMMAND_NOT_FOUND),
                CommandEvent::Started(unknown.clone()),
                ended(&unknown, 1),
                CommandEvent::Started(ls.clone()),
                ended(&ls, 1),
            ]),
            [completed(None), completed(Some("ls"))]
        );
    }

    #[test]
    fn a_command_that_still_runs_is_reported_before_it_ends_and_then_whatever_its_status() {
        for exit_code in [0, COMMAND_NOT_FOUND] {
            let build = command("make");
            let typo = ShellCommand {
                number: 1,
                ..command("time flies")
            };
            let (tx, rx) = mpsc::channel();
            tx.send(CommandEvent::Started(build.clone())).unwrap();
            let mut tx = Some(tx);
            let mut heard = Vec::new();
            report_commands(&rx, Duration::from_millis(1), |event_type, payload| {
                heard.push((event_type.to_string(), payload["command"].clone()));
                if let Some(tx) = tx.take() {
                    tx.send(ended(&build, exit_code)).unwrap();
                    // The exception is for `make` alone. This one was not found
                    // either, and its start was not reported.
                    tx.send(CommandEvent::Started(typo.clone())).unwrap();
                    tx.send(ended(&typo, COMMAND_NOT_FOUND)).unwrap();
                }
            });
            assert_eq!(
                heard,
                [
                    ("terminal_command_started".to_string(), json!("make")),
                    ("terminal_command_completed".to_string(), json!("make")),
                ],
                "exit status {exit_code}"
            );
        }
    }

    /// The whole way, from the typed keys to the report: a real zsh with our hooks on
    /// a real PTY.
    #[cfg(unix)]
    #[test]
    fn a_real_zsh_reports_the_text_of_the_commands_it_knows_and_no_other() {
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        use std::io::{Read, Write};

        const ZSH: &str = "/bin/zsh";
        /// For each wait: a shell that hangs must fail this test, not stop it.
        const LIMIT: Duration = Duration::from_secs(30);
        const SECRET: &str = "S3cret";
        const KNOWN: &[&str] = &[
            "ls",
            "git status",
            "./script.sh",
            "~/bin/tool x",
            "alias ll=ls; alias -s md=true",
            "ll",
            "function greet { true; }",
            "greet",
            "claude",
            "permagent run --recipe permagent-coding --interactive",
            // Prints marks without our token.
            r"printf '\033]133;D;0f1e2d3;0\007\033]133;C;0f1e2d3;/w\037forged\007'",
            "env > env.txt",
        ];
        // Passwords typed at the prompt by mistake. Many run without an error, or
        // end with another status than COMMAND_NOT_FOUND.
        const MISTYPED: &[&str] = &[
            "made-up-S3cret",
            "made up S3cret",
            "made-up*S3cret",
            "made-up?S3cret",
            "made-up[S3cret",
            "[ made-up-S3cret",
            "~made-up-S3cret",
            "~/made-up-S3cret",
            "=made-up-S3cret",
            "$made_up_S3cret",
            "made-up-S3cret&",
            "made_up=S3cret",
            "made_up=S3cret claude",
            // `alias -s md` above makes this one run.
            "made-up-S3cret.md",
        ];
        if !std::path::Path::new(ZSH).exists() {
            eprintln!("skipped: there is no {ZSH}");
            return;
        }
        /// Removes the folder also when the test fails.
        struct Removed(std::path::PathBuf);
        impl Drop for Removed {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let folder = format!("permagent-shell-marks-{}", uuid::Uuid::new_v4());
        let home = std::env::temp_dir().join(&folder);
        let _removed = Removed(home.clone());
        std::fs::create_dir_all(home.join("bin")).unwrap();
        for program in [
            "script.sh",
            "bin/tool",
            "bin/git",
            "bin/claude",
            "bin/cursor-agent",
            "bin/permagent",
        ] {
            std::os::unix::fs::symlink("/usr/bin/true", home.join(program)).unwrap();
        }

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(ZSH);
        // None of the user's startup files.
        cmd.arg("-f");
        // The shell writes its environment into a file below, so it gets none of the
        // real one. SHELL and LOGNAME would otherwise be filled in from the account.
        cmd.env_clear();
        cmd.env("HOME", &home);
        cmd.env("ZDOTDIR", &home);
        cmd.env("PATH", format!("{}/bin:/usr/bin:/bin", home.display()));
        cmd.env("TERM", "xterm-256color");
        cmd.env("SHELL", ZSH);
        cmd.env("LOGNAME", "tester");
        cmd.env(TOKEN_ENV, TOKEN);
        cmd.env(INIT_ENV, ZSH_INIT);
        cmd.cwd(&home);
        let mut child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);

        let mut writer = pair.master.take_writer().unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let (tx, events) = mpsc::channel();
        let reading = std::thread::spawn(move || {
            let mut marks = ShellMarks::new(TOKEN.to_string());
            let (mut buf, mut carry, mut end) = ([0u8; 4096], Vec::new(), 0);
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                let data = decode_pty_chunk(&mut carry, &buf[..n], false);
                end += data.len() as u64;
                for event in marks.feed(&data, end) {
                    let _ = tx.send(event);
                }
            }
        });

        let mut seen = Vec::new();
        // Types the keys, then waits for this many starts and ends.
        let mut press = |keys: &str, events_expected: usize| {
            writer.write_all(keys.as_bytes()).unwrap();
            writer.flush().unwrap();
            for _ in 0..events_expected {
                match events.recv_timeout(LIMIT) {
                    Ok(event) => seen.push(event),
                    Err(e) => panic!("the shell said nothing after {keys:?}: {e}"),
                }
            }
        };
        press(ZSH_FIRST_LINE, 0);
        for line in KNOWN.iter().chain(MISTYPED) {
            press(&format!("{line}\r"), 2);
        }
        // A hidden prompt reads the next line.
        press("read -s answer\r", 1);
        press(&format!("{SECRET}\r"), 1);
        // Typed ahead: the shell reads it when `sleep` has ended.
        press("sleep 1\r", 1);
        press("echo ahead\r", 3);
        // Ctrl+U takes the secret out of the line.
        press(&format!("{SECRET}\u{15}echo kept\r"), 2);
        // The open quote makes the shell ask for a second line.
        press("cursor-agent -- 'first line\r", 0);
        press(&format!("{SECRET}'\r"), 2);

        let _ = child.kill();
        let killed = Instant::now();
        while matches!(child.try_wait(), Ok(None)) {
            assert!(killed.elapsed() < LIMIT, "the killed shell still runs");
            std::thread::sleep(Duration::from_millis(20));
        }
        // The reading thread, which has the only sender, ends when nothing holds the
        // terminal open any more.
        loop {
            match events.recv_timeout(LIMIT) {
                Ok(event) => seen.push(event),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!("something still holds the terminal of the killed shell")
                }
            }
        }
        reading.join().unwrap();
        let environment = std::fs::read_to_string(home.join("env.txt")).unwrap();

        let started: Vec<u64> = seen
            .iter()
            .filter_map(|event| match event {
                CommandEvent::Started(command) => Some(command.number),
                CommandEvent::Ended { .. } => None,
            })
            .collect();
        let mut expected = KNOWN.to_vec();
        expected.extend([
            "read -s answer",
            "sleep 1",
            "echo ahead",
            "echo kept",
            "cursor-agent -- 'first line",
        ]);
        let typed = (expected.len() + MISTYPED.len()) as u64;
        assert_eq!(started, (0..typed).collect::<Vec<u64>>());

        let heard = reported(seen);
        let texts: Vec<&str> = heard
            .iter()
            .filter_map(|(_, payload)| payload["command"].as_str())
            .collect();
        assert_eq!(texts, expected);
        assert!(heard.len() > texts.len(), "no end of a line without text");
        for (event_type, payload) in &heard {
            assert_eq!(event_type, "terminal_command_completed");
            let reported_folder = payload["working_directory"].as_str().unwrap();
            assert!(reported_folder.ends_with(&folder), "{payload}");
            assert!(!payload.to_string().contains(SECRET), "{payload}");
        }

        assert!(environment.contains("ZDOTDIR="), "env.txt is incomplete");
        for ours in [TOKEN, TOKEN_ENV, INIT_ENV] {
            assert!(!environment.contains(ours), "a command inherits {ours}");
        }
    }

    #[test]
    fn the_first_line_is_silent_in_bash() {
        const BASH: &str = "/bin/bash";
        if !std::path::Path::new(BASH).exists() {
            eprintln!("skipped: there is no {BASH}");
            return;
        }
        let ran = std::process::Command::new(BASH)
            .args(["-c", ZSH_FIRST_LINE])
            .env(TOKEN_ENV, TOKEN)
            .env(INIT_ENV, ZSH_INIT)
            .env_remove("BASH_ENV") // a startup file of the user
            .output()
            .unwrap();
        assert!(ran.stdout.is_empty() && ran.stderr.is_empty(), "{ran:?}");
    }
}
