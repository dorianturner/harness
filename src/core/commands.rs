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
    ]
}
