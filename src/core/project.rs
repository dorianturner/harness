use std::{fs, process::Command};

#[derive(Clone, Debug, Default)]
pub struct ProjectContext {
    pub has_flake: bool,
    pub files: Vec<&'static str>,
    pub git_status: Option<String>,
}

impl ProjectContext {
    pub fn discover() -> Self {
        let mut context = Self::default();
        let known_files = [
            "flake.nix",
            "Cargo.toml",
            "package.json",
            "build.sbt",
            "pyproject.toml",
            "go.mod",
        ];

        for file in known_files {
            if fs::metadata(file).is_ok_and(|metadata| metadata.is_file()) {
                if file == "flake.nix" {
                    context.has_flake = true;
                }
                context.files.push(file);
            }
        }

        context.git_status = git_status_short();
        context
    }

    pub fn to_prompt_dsl(&self) -> String {
        let mut prompt = String::from("project_context:\n");
        prompt.push_str(&format!("  has_flake_nix: {}\n", self.has_flake));

        if !self.files.is_empty() {
            prompt.push_str("  detected_files:\n");
            for file in &self.files {
                prompt.push_str(&format!("    - {file}\n"));
            }
        }

        if let Some(status) = &self.git_status {
            if !status.trim().is_empty() {
                prompt.push_str("  git_status: |\n");
                for line in status.lines().take(80) {
                    prompt.push_str("    ");
                    prompt.push_str(line);
                    prompt.push('\n');
                }
            }
        }

        prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_dsl_includes_detected_files_and_git_status() {
        let context = ProjectContext {
            has_flake: true,
            files: vec!["flake.nix", "Cargo.toml"],
            git_status: Some(" M src/main.rs\n".to_owned()),
        };

        let prompt = context.to_prompt_dsl();
        assert!(prompt.contains("has_flake_nix: true"));
        assert!(prompt.contains("- flake.nix"));
        assert!(prompt.contains("M src/main.rs"));
    }
}

fn git_status_short() -> Option<String> {
    let output = Command::new("git")
        .args(["status", "--short"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}
