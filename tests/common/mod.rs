use tokio::process::Command;

/// A test's flags/defaults should not depend on the developer's server config.
pub fn romcp_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_romcp"));
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("ROMCP_")
        {
            command.env_remove(name);
        }
    }
    command.kill_on_drop(true);
    command
}
