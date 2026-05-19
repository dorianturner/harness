use anyhow::{Context, Result, anyhow};
use tokio::{process::Command, time::Duration};

#[derive(Clone, Debug)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub environment: CommandEnvironment,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandEnvironment {
    NixDevelop,
    PlainShell,
}

impl CommandEnvironment {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NixDevelop => "nix develop",
            Self::PlainShell => "shell",
        }
    }
}

#[derive(Clone, Debug)]
pub struct NixShellRunner {
    timeout: Duration,
}

impl Default for NixShellRunner {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(120),
        }
    }
}

impl NixShellRunner {
    pub async fn run(
        &self,
        command: &str,
        environment: CommandEnvironment,
    ) -> Result<CommandOutput> {
        validate_command(command)?;

        let output = tokio::time::timeout(self.timeout, self.spawn(command, environment))
            .await
            .map_err(|_| anyhow!("command timed out after {} seconds", self.timeout.as_secs()))??;

        Ok(output)
    }

    async fn spawn(&self, command: &str, environment: CommandEnvironment) -> Result<CommandOutput> {
        let mut process = match environment {
            CommandEnvironment::NixDevelop => {
                let mut process = Command::new("nix");
                process.arg("develop").arg("-c").arg("sh").arg("-lc");
                process
            }
            CommandEnvironment::PlainShell => {
                let mut process = Command::new("sh");
                process.arg("-lc");
                process
            }
        };

        let output = process.arg(command).output().await.with_context(|| {
            format!(
                "failed to run command in {}: {command}",
                environment.label()
            )
        })?;

        Ok(CommandOutput {
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            environment,
        })
    }
}

fn validate_command(command: &str) -> Result<()> {
    if command.trim().is_empty() {
        return Err(anyhow!("command cannot be empty"));
    }

    if command.as_bytes().contains(&0) {
        return Err(anyhow!("command cannot contain NUL bytes"));
    }

    Ok(())
}
