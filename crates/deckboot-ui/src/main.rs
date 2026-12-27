use std::process::ExitCode;

use deckboot_ui::app::run_poc_app;
use deckboot_ui::runtime::{CliConfig, CliOutcome};

fn main() -> ExitCode {
    match CliConfig::from_env() {
        Ok(CliOutcome::ShowHelp) => {
            println!("{}", CliConfig::USAGE);
            ExitCode::SUCCESS
        }
        Ok(CliOutcome::ShowVersion) => {
            println!("{}", deckboot_ui::banner());
            ExitCode::SUCCESS
        }
        Ok(CliOutcome::Run(config)) => run_poc_app(config),
        Err(err) => {
            eprintln!("deckboot-ui: {err}");
            ExitCode::from(2)
        }
    }
}
