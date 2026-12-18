//! Workspace-local registrations live in the user's state database. Inspecting
//! a configuration never executes it and does not print its argument values.
use super::*;

fn registration(name: &str, argv: &[String]) -> Result<Value> {
    let (command, args) = argv
        .split_first()
        .context("use /mcp add NAME COMMAND [ARGS]")?;
    let config = json!({"type":"stdio","command":command,"args":args});
    fixo_integrations::stdio_config(name, &config)?;
    Ok(config)
}
impl Client<'_> {
    fn changeable(&self, name: &str) -> Result<()> {
        ensure!(
            !self.args.allow_mcp.iter().any(|grant| grant
                .split_once(':')
                .is_some_and(|(server, _)| server == name)),
            "remove the active --allow-mcp grant before changing this server"
        );
        Ok(())
    }
    pub(super) fn add_server(&self, name: &str, argv: &[String]) -> Result<String> {
        self.changeable(name)?;
        let config = registration(name, argv)?;
        self.store.register_server(self.root, name, &config)?;
        Ok(format!(
            "Registered {name} for this workspace. Use --allow-mcp {name}:TOOL to grant a tool."
        ))
    }
    pub(super) fn mcp(&self, arg: &str) -> Result<String> {
        let (action, rest) = arg
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((arg.trim(), ""));
        let rest = rest.trim();
        match action {
            "" | "list" if rest.is_empty() => {
                let sources = self.grants()?.server_sources(self.root)?;
                let mut names = vec![format!(
                    "Configured servers · {} · granted tools {:?}",
                    sources.len(),
                    self.args.allow_mcp
                )];
                for (name, (source, config)) in sources {
                    let status = if fixo_integrations::stdio_config(&name, &config).is_ok() {
                        "stdio"
                    } else {
                        "invalid or unsupported"
                    };
                    names.push(format!("{name} · {source} · {status}"));
                }
                Ok(names.join("\n"))
            }
            "test" => {
                let sources = self.grants()?.server_sources(self.root)?;
                let (source, config) = sources.get(rest).context("unknown MCP server")?;
                fixo_integrations::stdio_config(rest, config)?;
                Ok(format!(
                    "{rest} · {source} · valid stdio configuration · process not started"
                ))
            }
            "add" => {
                let (name, command) = rest
                    .split_once(char::is_whitespace)
                    .context("use /mcp add NAME COMMAND [ARGS]")?;
                let command = command.trim();
                let argv: Vec<String> = if command.starts_with('[') {
                    serde_json::from_str(command)
                        .context("expected JSON array of command and arguments")?
                } else {
                    command.split_whitespace().map(str::to_owned).collect()
                };
                self.add_server(name, &argv)
            }
            "remove" | "rm" => {
                self.changeable(rest)?;
                self.store.unregister_server(self.root, rest)?;
                Ok(format!(
                    "Removed workspace server {rest}. An inherited entry with the same name may now apply."
                ))
            }
            _ => bail!("use /mcp list | add NAME COMMAND [ARGS] | remove NAME | test NAME"),
        }
    }
}
