use tokio::process::Command;

// Scrub both providers for every agent, including credentials inherited by tools.
pub const SCRUBBED_VARIABLES: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
];

pub fn scrub(command: &mut Command) {
    for name in SCRUBBED_VARIABLES {
        command.env_remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn child_does_not_inherit_keys() {
        let mut command = Command::new("/bin/sh");
        for key in SCRUBBED_VARIABLES {
            command.env(key, "test-secret");
        }
        command.arg("-c").arg("env");
        scrub(&mut command);
        let output = command.output().await.unwrap();
        let output = String::from_utf8(output.stdout).unwrap();
        for key in SCRUBBED_VARIABLES {
            assert!(
                !output
                    .lines()
                    .any(|line| line.starts_with(&format!("{key}=")))
            );
        }
    }
}
