//! `model-store`: look at and try the shared model folder.

use model_store::{AppId, Digest, Error, Event, Model, ModelFile, Source, Store, Wanted};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

const HELP: &str = "\
Usage: model-store [--folder PATH] COMMAND

  list                      show the models in the shared folder
  get --app ID --name FILE --sha256 SUM --size BYTES URL-OR-FILE
                            get a model for an app and print where it is
  release --app ID SUM...   say that an app no longer needs these files
  clean [--delete]          show files no app needs, and delete them if asked";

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
    let folder = option(&mut args, "--folder")?;
    if args.is_empty() || args[0] == "--help" {
        println!("{HELP}");
        return Ok(());
    }
    let command = args.remove(0);
    let open = || match &folder {
        Some(folder) => Store::open(Path::new(folder)),
        None => Store::open_default(),
    };
    match command.as_str() {
        "list" => {
            for (_, model) in open()?.models()? {
                println!("{} ({})", model.name, model.format);
                for file in model.files {
                    println!("  {}  {}  {}", size(file.size), file.sha256, file.path);
                }
            }
        }
        "get" => {
            let mut need = |name| {
                option(&mut args, name)?.ok_or_else(|| Failure::from(format!("get needs {name}")))
            };
            let (app, name): (AppId, String) = (need("--app")?.parse()?, need("--name")?);
            let wanted = Wanted {
                sha256: need("--sha256")?.parse()?,
                size: need("--size")?.parse()?,
            };
            let [source] = &args[..] else {
                return Err("get needs one web address or file".into());
            };
            println!("{}", get(&open()?, &app, name, &wanted, source)?.display());
        }
        "release" => {
            let app: AppId = option(&mut args, "--app")?
                .ok_or("release needs --app")?
                .parse()?;
            let files = args
                .iter()
                .map(|a| a.parse())
                .collect::<Result<Vec<Digest>, _>>()?;
            open()?.unclaim(&app, &files)?;
        }
        "clean" => {
            let delete = args.iter().any(|a| a == "--delete");
            let store = open()?;
            let found = if delete {
                store.clean()?
            } else {
                store.unused()?
            };
            for file in &found.files {
                println!("{}  {}", size(file.bytes), file.sha256);
            }
            let total = size(found.files.iter().map(|f| f.bytes).sum());
            println!(
                "{} {total}",
                if delete {
                    "Deleted"
                } else {
                    "No app needs these. Add --delete to free"
                }
            );
        }
        other => return Err(format!("unknown command {other:?}\n\n{HELP}").into()),
    }
    Ok(())
}

fn get(
    store: &Store,
    app: &AppId,
    name: String,
    wanted: &Wanted,
    source: &str,
) -> Result<PathBuf, Error> {
    let from = if source.contains("://") {
        Source::Url(source.into())
    } else {
        Source::File(source.into())
    };
    let format = Path::new(&name)
        .extension()
        .map_or("unknown".into(), |e| e.to_string_lossy().into_owned());
    let model = Model {
        name: name.clone(),
        format,
        license: None,
        source: source.contains("://").then(|| source.to_owned()),
        files: vec![ModelFile {
            path: name,
            sha256: wanted.sha256.clone(),
            size: wanted.size,
        }],
    };
    model.id()?;
    store.claim(app, app.as_str(), std::slice::from_ref(&wanted.sha256))?;
    let mut shown = String::new();
    let path = store.get(app, wanted, &from, &AtomicBool::new(false), &mut |event| {
        let line = match event {
            Event::Waiting => "waiting for another app to get this file".into(),
            Event::Downloaded { bytes, total } => {
                format!("downloading: {}%", bytes * 100 / total.max(1))
            }
            Event::Checking => "checking".into(),
        };
        if line != shown {
            eprintln!("{line}");
            shown = line;
        }
    })?;
    store.describe(&model)?;
    Ok(path)
}

fn option(args: &mut Vec<String>, name: &str) -> Result<Option<String>, Failure> {
    let Some(at) = args.iter().position(|a| a == name) else {
        return Ok(None);
    };
    if at + 1 >= args.len() {
        return Err(format!("{name} needs a value").into());
    }
    args.remove(at);
    Ok(Some(args.remove(at)))
}

fn size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{:.1} MB", bytes as f64 / 1e6)
    }
}
