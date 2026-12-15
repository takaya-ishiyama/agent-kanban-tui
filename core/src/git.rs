use crate::{Result, run};
use std::process::Command;

fn git(path: &str, args: &[&str]) -> Result<String> {
    run(Command::new("git").arg("-C").arg(path).args(args))
}

pub fn branch(path: &str) -> Result<String> {
    git(path, &["rev-parse", "--abbrev-ref", "HEAD"])
}
