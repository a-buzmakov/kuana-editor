//! MCP (Model Context Protocol) servers for agent sessions: the `ai.mcp_servers`
//! settings, handed to ACP agents in `session/new` / `session/load`. A server
//! is a program speaking JSON-RPC over stdio, one message per line; the agent
//! starts it and uses its tools in its own way.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// One `ai.mcp_servers` entry: the program and how to run it.
#[derive(Deserialize, JsonSchema, Default, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct ServerSettings {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// The servers as ACP's `mcpServers` (stdio ones).
pub fn acp_servers(servers: &BTreeMap<String, ServerSettings>) -> Vec<Value> {
    servers
        .iter()
        .filter(|(_, s)| !s.command.trim().is_empty())
        .map(|(name, s)| {
            json!({
                "name": name,
                "command": s.command,
                "args": s.args,
                "env": s.env.iter().map(|(name, value)| json!({ "name": name, "value": value })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_become_acp_servers() {
        let mut servers = BTreeMap::new();
        servers.insert("db".to_string(), ServerSettings { command: "db-mcp".into(), args: vec!["--ro".into()], env: [("TOKEN".to_string(), "x".to_string())].into() });
        servers.insert("empty".to_string(), ServerSettings::default());
        let acp = acp_servers(&servers);
        assert_eq!(acp, vec![json!({ "name": "db", "command": "db-mcp", "args": ["--ro"], "env": [{ "name": "TOKEN", "value": "x" }] })]);
    }
}
