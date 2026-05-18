use anyhow::{Context, Result, anyhow};
use tokio::{process::Command, time::Duration};

#[derive(Clone, Debug)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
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
    pub async fn run(&self, command: &str) -> Result<CommandOutput> {
        validate_command(command)?;

        let output = tokio::time::timeout(self.timeout, self.spawn(command))
            .await
            .map_err(|_| anyhow!("command timed out after {} seconds", self.timeout.as_secs()))??;

        Ok(output)
    }

    async fn spawn(&self, command: &str) -> Result<CommandOutput> {
        let output = Command::new("nix")
            .arg("develop")
            .arg("-c")
            .arg("sh")
            .arg("-lc")
            .arg(command)
            .output()
            .await
            .with_context(|| format!("failed to run command in nix develop: {command}"))?;

        Ok(CommandOutput {
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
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
