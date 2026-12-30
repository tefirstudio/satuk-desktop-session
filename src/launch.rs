use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::environment;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandError {
    UnterminatedQuote,
    EmptyCommand,
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommandError::UnterminatedQuote => {
                formatter.write_str("unterminated quote in command line")
            }
            CommandError::EmptyCommand => {
                formatter.write_str("command line does not name a program")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub program: String,
    pub arguments: Vec<String>,
}

const REMOVED_FIELD_CODES: [char; 10] = ['f', 'F', 'u', 'U', 'd', 'D', 'n', 'N', 'v', 'm'];

pub fn tokenize(input: &str) -> Result<Vec<String>, CommandError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' | '\r' => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            '\\' => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                } else {
                    current.push('\\');
                }
                started = true;
            }
            '"' => {
                started = true;
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    match inner {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => match chars.peek().copied() {
                            Some('$' | '`' | '"' | '\\') => {
                                current.push(chars.next().expect("peeked character"));
                            }
                            _ => current.push('\\'),
                        },
                        other => current.push(other),
                    }
                }
                if !closed {
                    return Err(CommandError::UnterminatedQuote);
                }
            }
            '\'' => {
                started = true;
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        closed = true;
                        break;
                    }
                    current.push(inner);
                }
                if !closed {
                    return Err(CommandError::UnterminatedQuote);
                }
            }
            other => {
                current.push(other);
                started = true;
            }
        }
    }
    if started {
        tokens.push(current);
    }
    Ok(tokens)
}

pub fn strip_field_codes(argument: &str) -> String {
    let mut out = String::with_capacity(argument.len());
    let mut chars = argument.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.peek().copied() {
                Some(code) if REMOVED_FIELD_CODES.contains(&code) => {
                    chars.next();
                }
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                _ => out.push('%'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_at_file_prefix(token: &str) -> bool {
    if token.len() < 3 || !token.starts_with('@') || !token.ends_with('@') {
        return false;
    }
    let inner = &token[1..token.len() - 1];
    !inner.contains('@')
}

pub fn parse_exec(exec: &str) -> Result<ParsedCommand, CommandError> {
    let mut tokens: Vec<String> = tokenize(exec)?
        .into_iter()
        .map(|token| strip_field_codes(&token))
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.first().is_some_and(|first| is_at_file_prefix(first)) {
        tokens.remove(0);
    }
    let Some(program) = tokens.first().cloned() else {
        return Err(CommandError::EmptyCommand);
    };
    Ok(ParsedCommand {
        program,
        arguments: tokens[1..].to_vec(),
    })
}

pub fn parse_override(value: &OsStr) -> Result<ParsedCommand, CommandError> {
    let text = value.to_string_lossy();
    let tokens = tokenize(&text)?;
    let Some(program) = tokens.first().cloned() else {
        return Err(CommandError::EmptyCommand);
    };
    Ok(ParsedCommand {
        program,
        arguments: tokens[1..].to_vec(),
    })
}

pub fn is_executable(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

pub fn find_in_path(name: &str, search_path: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.contains('/') {
        let candidate = PathBuf::from(name);
        return is_executable(&candidate).then_some(candidate);
    }
    for directory in search_path.split(':') {
        if directory.is_empty() {
            continue;
        }
        let candidate = Path::new(directory).join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub fn resolve(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let candidate = PathBuf::from(program);
        return is_executable(&candidate).then_some(candidate);
    }
    let search = std::env::var_os("PATH").unwrap_or_default();
    find_in_path(program, &search.to_string_lossy())
}

pub fn spawn(
    command: &ParsedCommand,
    variables: &[(String, String)],
) -> std::io::Result<std::process::Child> {
    let mut cmd = Command::new(&command.program);
    cmd.args(&command.arguments);
    environment::apply(&mut cmd, variables);
    cmd.stdin(std::process::Stdio::null());
    cmd.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_splits_on_whitespace() {
        assert_eq!(tokenize("a b c").expect("tokens"), ["a", "b", "c"]);
        assert_eq!(
            tokenize("  spaced \t out\n").expect("tokens"),
            ["spaced", "out"]
        );
    }

    #[test]
    fn tokenize_handles_quoting_and_escapes() {
        assert_eq!(
            tokenize("say \"hello world\" 'keep \" as is'").expect("tokens"),
            ["say", "hello world", "keep \" as is"]
        );
        assert_eq!(
            tokenize("path/to/exe --arg=v").expect("tokens"),
            ["path/to/exe", "--arg=v"]
        );
        assert_eq!(
            tokenize("\"dollar \\$ stays\"").expect("tokens"),
            ["dollar $ stays"]
        );
        assert_eq!(
            tokenize("plain\\ escape").expect("tokens"),
            ["plain escape"]
        );
        assert_eq!(tokenize("\"\" empty").expect("tokens"), ["", "empty"]);
    }

    #[test]
    fn tokenize_rejects_unterminated_quotes() {
        assert_eq!(tokenize("\"open"), Err(CommandError::UnterminatedQuote));
        assert_eq!(tokenize("'open"), Err(CommandError::UnterminatedQuote));
    }

    #[test]
    fn strip_field_codes_removes_only_the_deprecated_set() {
        assert_eq!(strip_field_codes("%F"), "");
        assert_eq!(strip_field_codes("-p%u"), "-p");
        assert_eq!(strip_field_codes("100%%"), "100%");
        assert_eq!(strip_field_codes("%s"), "%s");
        assert_eq!(strip_field_codes("mix %f %m %v end"), "mix    end");
    }

    #[test]
    fn parse_exec_handles_quoted_programs_and_field_codes() {
        let parsed = parse_exec("\"/opt/app dir/quoted\" --flag %F rest").expect("parsed");
        assert_eq!(parsed.program, "/opt/app dir/quoted");
        assert_eq!(parsed.arguments, ["--flag", "rest"]);
    }

    #[test]
    fn parse_exec_drops_the_at_file_prefix() {
        let parsed = parse_exec("@prefix@ real-app --go").expect("parsed");
        assert_eq!(parsed.program, "real-app");
        assert_eq!(parsed.arguments, ["--go"]);
        let kept = parse_exec("normal-app @middle@value").expect("parsed");
        assert_eq!(kept.program, "normal-app");
        assert_eq!(kept.arguments, ["@middle@value"]);
    }

    #[test]
    fn parse_exec_percent_escapes() {
        let parsed = parse_exec("echo 100%%").expect("parsed");
        assert_eq!(parsed.arguments, ["100%"]);
    }

    #[test]
    fn parse_exec_rejects_empty_commands() {
        assert_eq!(parse_exec("   "), Err(CommandError::EmptyCommand));
        assert_eq!(parse_exec("%f"), Err(CommandError::EmptyCommand));
    }

    #[test]
    fn find_in_path_prefers_executable_files() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("satuk-launch-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let runnable = directory.join("runnable-tool");
        std::fs::write(&runnable, "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(&runnable, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let blocked = directory.join("blocked-tool");
        std::fs::write(&blocked, "text").expect("write");
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let search = format!("{}:/elsewhere", directory.display());
        assert_eq!(
            find_in_path("runnable-tool", &search),
            Some(runnable.clone())
        );
        assert_eq!(find_in_path("blocked-tool", &search), None);
        assert_eq!(find_in_path("absent-tool", &search), None);
        assert_eq!(
            find_in_path(&runnable.to_string_lossy(), &search),
            Some(runnable)
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn parse_override_splits_program_and_arguments() {
        let parsed = parse_override(OsStr::new("/bin/demo start --now")).expect("parsed");
        assert_eq!(parsed.program, "/bin/demo");
        assert_eq!(parsed.arguments, ["start", "--now"]);
        assert_eq!(
            parse_override(OsStr::new("\"quoted prog\" x"))
                .expect("parsed")
                .program,
            "quoted prog"
        );
        assert_eq!(
            parse_override(OsStr::new("   ")),
            Err(CommandError::EmptyCommand)
        );
    }
}
