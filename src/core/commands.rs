#[derive(Clone, Debug)]
pub struct CommandDefinition {
    pub name: &'static str,
    pub description: &'static str,
}

pub fn command_definitions() -> &'static [CommandDefinition] {
    &[
        CommandDefinition {
            name: "/help",
            description: "Show commands generated from the command registry.",
        },
        CommandDefinition {
            name: "/provider",
            description: "Choose a model provider and enter any required credentials.",
        },
        CommandDefinition {
            name: "/new",
            description: "Start a fresh conversation.",
        },
        CommandDefinition {
            name: "/load",
            description: "Load a saved local conversation.",
        },
        CommandDefinition {
            name: "/delete",
            description: "Delete an old saved conversation.",
        },
        CommandDefinition {
            name: "/btw",
            description: "Submit a quick by-the-way follow-up prompt.",
        },
        CommandDefinition {
            name: "/run",
            description: "Run a shell command inside nix develop.",
        },
        CommandDefinition {
            name: "/skills",
            description: "List callable Markdown skills.",
        },
        CommandDefinition {
            name: "/skill",
            description: "Call a Markdown skill for a prompt.",
        },
        CommandDefinition {
            name: "/options",
            description: "Toggle system prompt modes.",
        },
        CommandDefinition {
            name: "/access",
            description: "Toggle confirmation separately for command runs and file writes.",
        },
    ]
}
