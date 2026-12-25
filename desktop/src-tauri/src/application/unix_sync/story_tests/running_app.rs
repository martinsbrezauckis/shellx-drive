//! An app that runs from one pass to the next, as it does all day. What it knows of the
//! files here helps it in the next pass, and it is gone when the app is killed.

use std::io::{BufRead, BufReader};

use super::*;

pub(super) struct RunningApp {
    child: Child,
    says: BufReader<std::process::ChildStdout>,
}

impl Drop for RunningApp {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// Does what the lines say that come in: an answer, and where to kill itself.
#[test]
#[ignore = "the app of a story, in a process of its own"]
fn the_app_of_a_story() {
    let Some(folder) = setting("DRIVE_STORY_FOLDER").map(PathBuf::from) else {
        return;
    };
    let runtime = started_in(&folder);
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for line in std::io::stdin().lines() {
        let (answer, kill_at): (String, String) = serde_json::from_str(&line.unwrap()).unwrap();
        env::set_var("DRIVE_STORY_ANSWER", answer);
        env::set_var("DRIVE_STORY_KILL_AT", kill_at);
        KILL_POINTS.store(0, Ordering::Relaxed);
        step_and_tell(&runtime, &executor);
        println!("DONE");
    }
}

impl Story {
    /// One step of the app, and what happens while it works.
    pub(super) fn step(
        &mut self,
        answer: Option<String>,
        kill: Kill,
        meanwhile: impl FnOnce(&mut Self),
    ) -> Option<String> {
        if !self.app_keeps_running {
            let child = self.begin(answer, kill);
            meanwhile(self);
            return self.end(child, kill);
        }
        let mut app = match self.app.take() {
            Some(app) => app,
            None => self.start_app(),
        };
        let kill_at = match kill {
            Kill::At(at) => at.to_string(),
            _ => String::new(),
        };
        let order = serde_json::to_string(&(answer.unwrap_or_default(), kill_at)).unwrap();
        let mut orders = app.child.stdin.as_ref().unwrap();
        std::io::Write::write_all(&mut orders, format!("{order}\n").as_bytes()).unwrap();
        meanwhile(self);
        let killed_from_here = if let Kill::After(time) = kill {
            std::thread::sleep(time);
            app.child.kill().ok();
            true
        } else {
            false
        };
        let mut text = String::new();
        loop {
            let mut line = String::new();
            if app.says.read_line(&mut line).unwrap() == 0 {
                let status = app.child.wait().unwrap();
                let killed = system::was_killed(status) && !matches!(kill, Kill::Never);
                assert!(killed, "{status} {text}");
                return self.told(&text, true, kill);
            }
            if line.trim_end() == "DONE" && !killed_from_here {
                self.app = Some(app);
                return self.told(&text, false, kill);
            }
            text.push_str(&line);
        }
    }

    fn start_app(&mut self) -> RunningApp {
        let step = self.command(None, Kill::Never);
        let (_, module) = module_path!().split_once("::").unwrap();
        let mut app = Command::new(step.get_program());
        app.args(["--ignored", "--exact", "--nocapture"])
            .arg(format!("{module}::the_app_of_a_story"))
            .envs(
                step.get_envs()
                    .filter_map(|(name, value)| Some((name, value?))),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = app.spawn().unwrap();
        let says = BufReader::new(child.stdout.take().unwrap());
        self.log.push("  the app starts".to_string());
        RunningApp { child, says }
    }
}
