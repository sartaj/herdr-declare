//! `runner` and `runner --status`: thin shell around hd-runner. Paths come from the manifest and the
//! `ORCH_*` / `HERDR_*` environment, so a scratch run is redirected with env alone.
use std::process::ExitCode;

pub fn runner(status: bool) -> ExitCode {
    if status {
        return match hd_runner::status(None) {
            Ok(Some(pid)) => {
                println!("runner: running (pid {pid})");
                ExitCode::SUCCESS
            }
            Ok(None) => {
                println!("runner: not running");
                ExitCode::from(1)
            }
            Err(e) => {
                eprintln!("runner: invalid config: {e}");
                ExitCode::from(1)
            }
        };
    }
    match hd_runner::run(hd_runner::RunnerOpts::default()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("runner: {e}");
            ExitCode::from(1)
        }
    }
}
