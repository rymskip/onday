//! The Safari safaridriver launches for automation, which ending the session
//! leaves running, still paired with the session it served.

use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::poll::{Backoff, poll_until};

const EXECUTABLE: &str = "/Safari.app/Contents/MacOS/Safari";
const AUTOMATION: &str = "--automation";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Quit the Safari running for automation. Safari allows one automation session
/// per machine, so the one running is the session just ended. A Safari started
/// without `--automation` is a person's own and is left alone.
pub(crate) async fn quit_automation_instance() -> Result<()> {
    let running = automation_pids(&processes().await?)?;
    if running.is_empty() {
        return Ok(());
    }
    for pid in &running {
        if let Err(error) = run("kill", &["-TERM", &pid.to_string()]).await {
            // One that exited between the listing and the signal is gone already.
            if automation_pids(&processes().await?)?.contains(pid) {
                return Err(error.context(format!("stop the automation Safari (pid {pid})")));
            }
        }
    }
    poll_until(
        || async {
            processes()
                .await
                .and_then(|listing| automation_pids(&listing))
                .is_ok_and(|pids| pids.is_empty())
        },
        EXIT_TIMEOUT,
        Backoff::SERVICE,
    )
    .await;
    let remaining = automation_pids(&processes().await?)?;
    if !remaining.is_empty() {
        bail!(
            "the automation Safari (pid {remaining:?}) was still running {EXIT_TIMEOUT:?} after being asked to quit"
        );
    }
    Ok(())
}

async fn processes() -> Result<String> {
    run("ps", &["-axo", "pid=,args="]).await
}

async fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = tokio::time::timeout(
        COMMAND_TIMEOUT,
        tokio::process::Command::new(program)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .with_context(|| format!("{program} did not finish within {COMMAND_TIMEOUT:?}"))?
    .with_context(|| format!("run {program}"))?;
    if !output.status.success() {
        bail!(
            "{program} {} failed ({}): {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).with_context(|| format!("read the output of {program}"))
}

/// The pids of `ps -o pid=,args=` lines that run Safari with `--automation`.
fn automation_pids(listing: &str) -> Result<Vec<u32>> {
    listing
        .lines()
        .filter_map(|line| line.trim_start().split_once(char::is_whitespace))
        .filter(|(_, args)| {
            let mut words = args.split_whitespace();
            words
                .next()
                .is_some_and(|executable| executable.ends_with(EXECUTABLE))
                && words.any(|word| word == AUTOMATION)
        })
        .map(|(pid, _)| {
            pid.parse()
                .with_context(|| format!("read the pid {pid:?} of an automation Safari"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::automation_pids;

    #[test]
    fn only_a_safari_running_for_automation_is_picked() {
        let listing = "\
            1 /sbin/launchd\n\
            32720 /System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app/Contents/MacOS/Safari -ApplePersistenceIgnoreStateQuietly YES --automation\n\
            400 /Applications/Safari.app/Contents/MacOS/Safari\n\
            401 /usr/bin/grep /Safari.app/Contents/MacOS/Safari --automation\n\
            402 /usr/bin/safaridriver --port=4444\n";
        assert_eq!(automation_pids(listing).ok(), Some(vec![32720]));
    }

    #[test]
    fn nothing_running_is_no_pid() {
        assert_eq!(automation_pids("1 /sbin/launchd\n").ok(), Some(Vec::new()));
    }

    #[test]
    fn an_unreadable_pid_is_an_error() {
        let listing = "x1 /Applications/Safari.app/Contents/MacOS/Safari --automation\n";
        assert!(automation_pids(listing).is_err());
    }
}
