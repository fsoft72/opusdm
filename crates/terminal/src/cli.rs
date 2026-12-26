//! Command line of `opusdm-terminal`.

use std::path::PathBuf;

/// Usage text printed by `--help` and after a bad argument.
pub const USAGE: &str = "Usage: opusdm-terminal [-d DIR] [-e COMMAND | -x PROGRAM [ARGS...]]
       opusdm-terminal --drop-down
  -d, --working-directory DIR   start the shell in DIR
  -e, --command COMMAND         run COMMAND through the shell instead of a shell
  -x, --execute PROGRAM ARGS    run PROGRAM with the remaining arguments
  --drop-down                   show or hide the drop-down terminal
  -h, --help                    show this help";

/// What the terminal was asked to start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Directory the first shell starts in; the current one when missing.
    pub working_directory: Option<PathBuf>,
    /// Program and arguments to run instead of the user's shell.
    pub command: Option<Vec<String>>,
    /// Whether only the help was asked for.
    pub help: bool,
    /// Whether to show or hide the drop-down terminal; never set together
    /// with a working directory or a command.
    pub drop_down: bool,
    /// Hidden helper form `--agent-done ID SOCKET CODE`, typed by the agent
    /// after its command: tell the terminal listening on SOCKET that command
    /// ID ended with exit code CODE, then exit without opening a window.
    pub agent_done: Option<(u64, PathBuf, i32)>,
    /// Hidden helper form `--agent-mcp SOCKET`: serve the agent's MCP tool on
    /// stdio and relay its calls to the terminal listening on SOCKET.
    pub agent_mcp: Option<PathBuf>,
}

/// Parse the arguments after the program name.
pub fn parse_args(args: &[String]) -> Result<LaunchOptions, String> {
    let mut options = LaunchOptions::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut value = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i).cloned().ok_or_else(|| format!("{name} needs a value"))
        };
        match arg {
            "-h" | "--help" => options.help = true,
            "--drop-down" => options.drop_down = true,
            "-d" | "--working-directory" => options.working_directory = Some(PathBuf::from(value(arg)?)),
            "-e" | "--command" => {
                let shell = crate::pane::detect_user_shell();
                options.command = Some(vec![shell, "-c".into(), value(arg)?]);
            }
            "--agent-done" => {
                let id = value(arg)?;
                let socket = value(arg)?;
                let code = value(arg)?;
                let id = id.parse::<u64>().map_err(|_| format!("{arg}: bad id {id:?}"))?;
                let code = code.parse::<i32>().map_err(|_| format!("{arg}: bad exit code {code:?}"))?;
                options.agent_done = Some((id, PathBuf::from(socket), code));
            }
            "--agent-mcp" => options.agent_mcp = Some(PathBuf::from(value(arg)?)),
            "-x" | "--execute" => {
                let rest = args[i + 1..].to_vec();
                if rest.is_empty() { return Err(format!("{arg} needs a program")); }
                options.command = Some(rest);
                break;
            }
            _ => match arg.strip_prefix("--working-directory=") {
                Some(dir) => options.working_directory = Some(PathBuf::from(dir)),
                None => return Err(format!("unknown argument {arg:?}")),
            },
        }
        i += 1;
    }
    // Checked after the loop, so the order of the arguments does not matter.
    let has_launch_options = options.working_directory.is_some() || options.command.is_some();
    if options.drop_down && has_launch_options { return Err("--drop-down cannot be used with -d, -e or -x".to_string()); }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn no_arguments_give_a_plain_shell() {
        assert_eq!(parse_args(&[]), Ok(LaunchOptions::default()));
    }

    #[test]
    fn the_working_directory_is_read_in_both_forms() {
        let short = parse_args(&args(&["-d", "/tmp"])).unwrap();
        let long = parse_args(&args(&["--working-directory=/tmp"])).unwrap();
        assert_eq!(short.working_directory, Some(PathBuf::from("/tmp")));
        assert_eq!(long, short);
    }

    #[test]
    fn execute_takes_every_remaining_argument() {
        let options = parse_args(&args(&["-d", "/", "-x", "htop", "-d", "5"])).unwrap();
        assert_eq!(options.command, Some(args(&["htop", "-d", "5"])));
        assert_eq!(options.working_directory, Some(PathBuf::from("/")));
    }

    #[test]
    fn command_runs_through_the_shell() {
        let options = parse_args(&args(&["-e", "ls -l"])).unwrap();
        let command = options.command.unwrap();
        assert_eq!(&command[1..], &args(&["-c", "ls -l"])[..]);
    }

    #[test]
    fn agent_done_parses_id_socket_and_code() {
        let options = parse_args(&args(&["--agent-done", "12", "/run/x.sock", "130"])).unwrap();
        assert_eq!(options.agent_done, Some((12, PathBuf::from("/run/x.sock"), 130)));
        assert!(parse_args(&[]).unwrap().agent_done.is_none());
    }

    #[test]
    fn agent_done_with_a_bad_number_is_an_error() {
        assert!(parse_args(&args(&["--agent-done", "x", "/s", "0"])).is_err());
        assert!(parse_args(&args(&["--agent-done", "1", "/s", "zz"])).is_err());
        assert!(parse_args(&args(&["--agent-done", "-1", "/s", "0"])).is_err());
        assert!(parse_args(&args(&["--agent-done", "1", "/s"])).is_err());
    }

    #[test]
    fn agent_mcp_takes_a_socket_path() {
        let options = parse_args(&args(&["--agent-mcp", "/run/x.sock"])).unwrap();
        assert_eq!(options.agent_mcp, Some(PathBuf::from("/run/x.sock")));
        assert!(parse_args(&[]).unwrap().agent_mcp.is_none());
    }

    #[test]
    fn agent_mcp_without_a_value_is_an_error() {
        assert!(parse_args(&args(&["--agent-mcp"])).is_err());
    }

    #[test]
    fn drop_down_is_parsed_and_refuses_the_other_launch_options() {
        assert!(parse_args(&args(&["--drop-down"])).unwrap().drop_down);
        assert!(!parse_args(&[]).unwrap().drop_down);
        let refused = Err("--drop-down cannot be used with -d, -e or -x".to_string());
        for other in [&["-d", "/tmp"][..], &["--working-directory=/tmp"], &["-e", "ls"], &["-x", "htop"]] {
            let mut list = vec!["--drop-down"];
            list.extend(other);
            assert_eq!(parse_args(&args(&list)), refused, "{list:?}");
        }
        for other in [&["-d", "/tmp"][..], &["--working-directory=/tmp"], &["-e", "ls"]] {
            let mut list = other.to_vec();
            list.push("--drop-down");
            assert_eq!(parse_args(&args(&list)), refused, "{list:?}");
        }
    }

    #[test]
    fn drop_down_after_execute_belongs_to_the_program() {
        let options = parse_args(&args(&["-x", "prog", "--drop-down"])).unwrap();
        assert!(!options.drop_down);
        assert_eq!(options.command, Some(args(&["prog", "--drop-down"])));
    }

    #[test]
    fn bad_arguments_are_reported() {
        assert!(parse_args(&args(&["-d"])).is_err());
        assert!(parse_args(&args(&["-x"])).is_err());
        assert!(parse_args(&args(&["--bogus"])).is_err());
    }
}
