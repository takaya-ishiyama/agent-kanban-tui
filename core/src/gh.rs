use crate::run;
use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Serialize, Deserialize)]
pub struct Info {
    pub title: String,
    pub state: String,
}

pub fn view(path: &str, pr: bool, number: u32, open: bool) -> Option<Info> {
    let mut cmd = Command::new("gh");
    cmd.current_dir(path).env("GH_PROMPT_DISABLED", "1").args([
        if pr { "pr" } else { "issue" },
        "view",
        &number.to_string(),
    ]);
    if open {
        run(cmd.arg("--web")).ok()?;
        return Some(Info {
            title: String::new(),
            state: String::new(),
        });
    }
    serde_json::from_str(&run(cmd.args(["--json", "title,state"])).ok()?).ok()
}
