//! The `auri` CLI: one argv → one line JSON request → one line JSON response.

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use auri_protocol::{Request, RequestLine, Response, decode_escapes, decode_response, encode_line};

#[derive(Debug, PartialEq)]
struct Args {
    json: bool,
    request: Request,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, message)) => {
            eprintln!("auri: {message}");
            ExitCode::from(code)
        }
    }
}

fn run() -> Result<(), (u8, String)> {
    let argv: Vec<String> = env::args().skip(1).collect();
    let Args { json, request } = parse_args(&argv).map_err(|error| (2, error))?;
    let request = absolutize_screenshot_path(request).map_err(|error| (2, error))?;

    // `skill` is local: the host only puts the path in the agent's environment.
    if matches!(request, Request::Skill) {
        let path = env::var("AURI_SKILL").map_err(|_| (2, "AURI_SKILL is not set".to_owned()))?;
        println!("{path}");
        return Ok(());
    }

    let socket = env::var("AURI_SOCKET").map_err(|_| (2, "AURI_SOCKET is not set".to_owned()))?;
    let token = env::var("AURI_TOKEN").map_err(|_| (2, "AURI_TOKEN is not set".to_owned()))?;
    let stream = UnixStream::connect(socket)
        .map_err(|error| (1, format!("cannot connect to host: {error}")))?;

    let line = encode_line(&RequestLine {
        token,
        json,
        request,
    });
    let mut stream = BufReader::new(stream);
    writeln!(stream.get_mut(), "{line}")
        .map_err(|error| (1, format!("cannot send request: {error}")))?;

    let mut response_line = String::new();
    let read = stream
        .read_line(&mut response_line)
        .map_err(|error| (1, format!("cannot read response: {error}")))?;
    if read == 0 {
        return Err((1, "host closed the connection".to_owned()));
    }
    let response = decode_response(response_line.trim_end_matches(['\r', '\n']))
        .map_err(|error| (1, format!("invalid response: {error}")))?;
    match response {
        Response::Ok(text) => {
            println!("{text}");
            Ok(())
        }
        Response::Err(text) => Err((1, text)),
    }
}

/// Parse `auri <verb> [args] [--json]` into a request plus output mode.
fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut json = false;
    let mut raw = false;
    let mut lines = None;
    let mut name = None;
    let mut command = None;
    let mut admin = None;
    let mut client = None;
    let mut url = None;
    let mut x = None;
    let mut y = None;
    let mut dx = None;
    let mut dy = None;
    let mut path = None;
    let mut selector = None;
    let mut full_page = false;
    let mut positional: Vec<&str> = Vec::new();

    let mut iter = argv.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--raw" => raw = true,
            "--lines" => {
                lines = Some(parse_number(iter.next(), "--lines")?);
            }
            "--name" => {
                name = Some(iter.next().ok_or("--name needs a value")?.clone());
            }
            "--command" => {
                command = Some(iter.next().ok_or("--command needs a value")?.clone());
            }
            "--admin" => {
                let value = iter.next().ok_or("--admin needs on or off")?;
                admin = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    other => return Err(format!("--admin must be on|off, got `{other}`")),
                });
            }
            "--client" => {
                client = Some(iter.next().ok_or("--client needs a value")?.clone());
            }
            "--url" => {
                url = Some(iter.next().ok_or("--url needs a value")?.clone());
            }
            "--x" => {
                x = Some(parse_float(iter.next(), "--x")?);
            }
            "--y" => {
                y = Some(parse_float(iter.next(), "--y")?);
            }
            "--dx" => {
                dx = Some(parse_float(iter.next(), "--dx")?);
            }
            "--dy" => {
                dy = Some(parse_float(iter.next(), "--dy")?);
            }
            "--path" => {
                path = Some(iter.next().ok_or("--path needs a value")?.clone());
            }
            "--selector" => {
                selector = Some(iter.next().ok_or("--selector needs a value")?.clone());
            }
            "--full-page" => full_page = true,
            other if other.starts_with('-') => return Err(format!("unknown flag `{other}`")),
            other => positional.push(other),
        }
    }

    let request = match positional.as_slice() {
        ["list"] => Request::List,
        ["ask", target, prompt] => {
            let payload = if raw {
                decode_escapes(prompt).map_err(|error| format!("invalid --raw text: {error}"))?
            } else {
                prompt.as_bytes().to_vec()
            };
            Request::Ask {
                target: (*target).to_owned(),
                raw: payload,
            }
        }
        ["check", target] => Request::Check {
            target: (*target).to_owned(),
            lines,
        },
        ["note", "read", note] => Request::NoteRead {
            note: (*note).to_owned(),
            start: None,
            count: None,
        },
        ["note", "read", note, start] => Request::NoteRead {
            note: (*note).to_owned(),
            start: Some(parse_number_str(start, "start")?),
            count: None,
        },
        ["note", "read", note, start, count] => Request::NoteRead {
            note: (*note).to_owned(),
            start: Some(parse_number_str(start, "start")?),
            count: Some(parse_number_str(count, "count")?),
        },
        ["note", "write", note, text] => Request::NoteWrite {
            note: (*note).to_owned(),
            text: (*text).to_owned(),
        },
        ["note", "edit", note, old, new] => Request::NoteEdit {
            note: (*note).to_owned(),
            old: (*old).to_owned(),
            new: (*new).to_owned(),
        },
        ["note", "create"] => Request::NoteCreate { text: None, name },
        ["note", "create", text] => Request::NoteCreate {
            text: Some((*text).to_owned()),
            name,
        },
        ["note", "delete", note] => Request::NoteDelete {
            note: (*note).to_owned(),
        },
        ["terminal", "new"] => Request::TerminalNew { name, command },
        ["terminal", "remove", target] => Request::TerminalRemove {
            target: (*target).to_owned(),
        },
        ["agent", "new", new_name] => Request::AgentNew {
            name: (*new_name).to_owned(),
            command,
        },
        ["agent", "remove", target] => Request::AgentRemove {
            target: (*target).to_owned(),
        },
        ["agent", "role", target] => Request::AgentRole {
            target: (*target).to_owned(),
            admin: admin.ok_or("agent role needs --admin on|off")?,
        },
        ["skill"] => Request::Skill,
        ["browser", "new"] => Request::BrowserNew { name, client, url },
        ["browser", "remove", target] => Request::BrowserRemove {
            target: (*target).to_owned(),
        },
        ["browser", "clients"] => Request::BrowserClients,
        ["browser", "doctor"] => Request::BrowserDoctor,
        ["browser", "goto", target, url] => Request::BrowserGoto {
            target: (*target).to_owned(),
            url: (*url).to_owned(),
        },
        ["browser", "client", target, client] => Request::BrowserClient {
            target: (*target).to_owned(),
            client: (*client).to_owned(),
        },
        ["browser", "click", target] => {
            if x.is_some() != y.is_some() {
                return Err("browser click needs both --x and --y".to_owned());
            }
            if x.is_none() && selector.is_none() {
                return Err("browser click needs --x/--y or --selector".to_owned());
            }
            Request::BrowserClick {
                target: (*target).to_owned(),
                x,
                y,
                selector,
            }
        }
        ["browser", "scroll", target] => Request::BrowserScroll {
            target: (*target).to_owned(),
            x,
            y,
            dx: dx.unwrap_or(0.0),
            dy: dy.ok_or("browser scroll needs --dy")?,
        },
        ["browser", "type", target, text] => Request::BrowserType {
            target: (*target).to_owned(),
            selector,
            text: (*text).to_owned(),
        },
        ["browser", "key", target, key] => Request::BrowserKey {
            target: (*target).to_owned(),
            key: (*key).to_owned(),
        },
        ["browser", "screenshot", target] => Request::BrowserScreenshot {
            target: (*target).to_owned(),
            path,
            full_page,
        },
        ["browser", "state", target] => Request::BrowserState {
            target: (*target).to_owned(),
        },
        ["browser", "back", target] => Request::BrowserBack {
            target: (*target).to_owned(),
        },
        ["browser", "reload", target] => Request::BrowserReload {
            target: (*target).to_owned(),
        },
        _ => {
            return Err(format!(
                "unknown or incomplete command: {}",
                positional.join(" ")
            ));
        }
    };
    Ok(Args { json, request })
}

fn parse_number(value: Option<&String>, flag: &str) -> Result<u32, String> {
    let value = value.ok_or_else(|| format!("{flag} needs a number"))?;
    parse_number_str(value, flag)
}

fn parse_number_str(value: &str, label: &str) -> Result<u32, String> {
    value
        .parse()
        .map_err(|_| format!("{label} must be a non-negative integer, got `{value}`"))
}

fn parse_float(value: Option<&String>, flag: &str) -> Result<f64, String> {
    let value = value.ok_or_else(|| format!("{flag} needs a number"))?;
    parse_float_str(value, flag)
}

fn parse_float_str(value: &str, label: &str) -> Result<f64, String> {
    value
        .parse()
        .map_err(|_| format!("{label} must be a number, got '{value}'"))
}

/// Make a relative screenshot path absolute against the agent's working
/// directory, so the host writes the file where the caller expects it.
fn absolutize_screenshot_path(request: Request) -> Result<Request, String> {
    match request {
        Request::BrowserScreenshot {
            target,
            path: Some(path),
            full_page,
        } => {
            let path = std::path::Path::new(&path);
            let path = if path.is_absolute() {
                path.to_owned()
            } else {
                env::current_dir()
                    .map_err(|error| format!("cannot read working directory: {error}"))?
                    .join(path)
            };
            Ok(Request::BrowserScreenshot {
                target,
                path: Some(path.to_string_lossy().into_owned()),
                full_page,
            })
        }
        other => Ok(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use auri_protocol::decode_escapes;

    fn cli(args: &[&str]) -> Args {
        let argv = strs(args);
        parse_args(&argv).unwrap()
    }

    fn strs(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn parses_browser_verbs_and_flags() {
        assert_eq!(
            cli(&["browser", "new", "--client", "pixel-8", "--url", "example.com", "--name", "Docs"]),
            Args {
                json: false,
                request: Request::BrowserNew {
                    name: Some("Docs".into()),
                    client: Some("pixel-8".into()),
                    url: Some("example.com".into()),
                },
            }
        );
        assert_eq!(
            cli(&["browser", "click", "9", "--x", "12.5", "--y", "30"]).request,
            Request::BrowserClick { target: "9".into(), x: Some(12.5), y: Some(30.0), selector: None }
        );
        assert_eq!(
            cli(&["browser", "scroll", "9", "--dy", "-600"]).request,
            Request::BrowserScroll { target: "9".into(), x: None, y: None, dx: 0.0, dy: -600.0 }
        );
        assert!(parse_args(&strs(&["browser", "click", "9"])).is_err());
        assert!(parse_args(&strs(&["browser", "scroll", "9"])).is_err());
    }

    #[test]
    fn screenshot_paths_are_absolutized_before_sending() {
        let request = Request::BrowserScreenshot {
            target: "9".into(),
            path: Some("shot.png".into()),
            full_page: false,
        };
        let Request::BrowserScreenshot { path: Some(path), .. } =
            absolutize_screenshot_path(request).unwrap()
        else {
            panic!("screenshot path disappeared");
        };
        assert!(std::path::Path::new(&path).is_absolute(), "{path}");
    }

    #[test]
    fn parses_list_with_json_flag_anywhere() {
        assert_eq!(
            cli(&["--json", "list"]),
            Args {
                json: true,
                request: Request::List,
            }
        );
        assert_eq!(
            cli(&["list", "--json"]),
            Args {
                json: true,
                request: Request::List,
            }
        );
    }

    #[test]
    fn parses_ask_with_and_without_raw_escapes() {
        assert_eq!(
            cli(&["ask", "card:7", r"go\n\x03"]),
            Args {
                json: false,
                request: Request::Ask {
                    target: "card:7".into(),
                    raw: br"go\n\x03".to_vec(),
                },
            }
        );
        assert_eq!(
            cli(&["ask", "--raw", "card:7", r"go\n\x03"]),
            Args {
                json: false,
                request: Request::Ask {
                    target: "card:7".into(),
                    raw: decode_escapes(r"go\n\x03").unwrap(),
                },
            }
        );
    }

    #[test]
    fn parses_check_with_optional_line_count() {
        assert_eq!(
            cli(&["check", "card:7", "--lines", "9"]),
            Args {
                json: false,
                request: Request::Check {
                    target: "card:7".into(),
                    lines: Some(9),
                },
            }
        );
        assert_eq!(
            cli(&["check", "card:7"]),
            Args {
                json: false,
                request: Request::Check {
                    target: "card:7".into(),
                    lines: None,
                },
            }
        );
    }

    #[test]
    fn parses_every_note_verb() {
        assert_eq!(
            cli(&["note", "read", "note:3", "2", "5"]),
            Args {
                json: false,
                request: Request::NoteRead {
                    note: "note:3".into(),
                    start: Some(2),
                    count: Some(5),
                },
            }
        );
        assert_eq!(
            cli(&["note", "write", "note:3", "hello world"]),
            Args {
                json: false,
                request: Request::NoteWrite {
                    note: "note:3".into(),
                    text: "hello world".into(),
                },
            }
        );
        assert_eq!(
            cli(&["note", "edit", "note:3", "old", "new"]),
            Args {
                json: false,
                request: Request::NoteEdit {
                    note: "note:3".into(),
                    old: "old".into(),
                    new: "new".into(),
                },
            }
        );
        assert_eq!(
            cli(&["note", "create", "--name", "Ideas", "first"]),
            Args {
                json: false,
                request: Request::NoteCreate {
                    text: Some("first".into()),
                    name: Some("Ideas".into()),
                },
            }
        );
        assert_eq!(
            cli(&["note", "create"]),
            Args {
                json: false,
                request: Request::NoteCreate {
                    text: None,
                    name: None,
                },
            }
        );
        assert_eq!(
            cli(&["note", "delete", "note:3"]),
            Args {
                json: false,
                request: Request::NoteDelete {
                    note: "note:3".into(),
                },
            }
        );
    }

    #[test]
    fn parses_every_card_verb() {
        assert_eq!(
            cli(&["terminal", "new", "--name", "shell", "--command", "bash"]),
            Args {
                json: false,
                request: Request::TerminalNew {
                    name: Some("shell".into()),
                    command: Some("bash".into()),
                },
            }
        );
        assert_eq!(
            cli(&["terminal", "remove", "card:7"]),
            Args {
                json: false,
                request: Request::TerminalRemove {
                    target: "card:7".into(),
                },
            }
        );
        assert_eq!(
            cli(&["agent", "new", "worker", "--command", "claude"]),
            Args {
                json: false,
                request: Request::AgentNew {
                    name: "worker".into(),
                    command: Some("claude".into()),
                },
            }
        );
        assert_eq!(
            cli(&["agent", "remove", "card:7"]),
            Args {
                json: false,
                request: Request::AgentRemove {
                    target: "card:7".into(),
                },
            }
        );
        assert_eq!(
            cli(&["agent", "role", "card:7", "--admin", "off"]),
            Args {
                json: false,
                request: Request::AgentRole {
                    target: "card:7".into(),
                    admin: false,
                },
            }
        );
    }

    #[test]
    fn parses_skill_without_a_socket() {
        assert_eq!(
            cli(&["skill", "--json"]),
            Args {
                json: true,
                request: Request::Skill,
            }
        );
    }

    #[test]
    fn rejects_invalid_argv() {
        for args in [
            vec![],
            vec!["fly"],
            vec!["note"],
            vec!["note", "frobnicate"],
            vec!["ask", "card:7"],
            vec!["check", "card:7", "--lines", "many"],
            vec!["agent", "role", "card:7", "--admin", "maybe"],
            vec!["list", "--bogus"],
        ] {
            let argv: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            assert!(parse_args(&argv).is_err(), "accepted argv: {args:?}");
        }
    }
}
