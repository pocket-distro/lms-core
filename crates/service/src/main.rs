//! `model-service`: run the service, or see what it is doing.

use model_client::{Client, protocol};
use model_service::Service;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
Usage: model-service [--folder PATH] COMMAND

  run       run the service until you stop it with Control-C
  status    show the memory limit and the models that are loaded";

type Failure = Box<dyn std::error::Error>;

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: Vec<String>) -> Result<(), Failure> {
    let mut folder = protocol::default_folder();
    if args.first().is_some_and(|a| a == "--folder") {
        folder = args.get(1).map(PathBuf::from);
        args.drain(..args.len().min(2));
    }
    let folder = folder.ok_or("which folder? Use --folder PATH")?;
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["run"] => {
            let _service = Service::start(&folder)?;
            println!("Running in {}", folder.display());
            loop {
                std::thread::park();
            }
        }
        ["status"] => {
            let status = Client::with_folder("model-service.status", &folder).status()?;
            println!("{} of {} in use", size(status.used), size(status.limit));
            for model in status.models {
                let state = if model.busy { "busy" } else { "idle" };
                println!(
                    "  {}  {}  {}  {state}",
                    size(model.bytes),
                    model.model,
                    model.app
                );
            }
            Ok(())
        }
        [] | ["--help"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(HELP.into()),
    }
}

fn size(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}
