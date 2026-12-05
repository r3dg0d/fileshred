use crate::cli::Cli;
use crate::commands::opts_from;
use crate::config::Config;
use crate::output::print_json;
use anyhow::Result;
use serde::Serialize;

#[derive(Serialize)]
struct ConfigOut<'a> {
    schema_version: u32,
    kind: &'static str,
    #[serde(flatten)]
    loaded: &'a crate::config::Loaded,
    default_path: Option<std::path::PathBuf>,
}

pub fn run(cli: &Cli) -> Result<i32> {
    let opts = opts_from(cli);
    let loaded = Config::load(cli.config.as_deref())?;
    if opts.json {
        print_json(
            opts,
            &ConfigOut {
                schema_version: 1,
                kind: "fileshred.config",
                loaded: &loaded,
                default_path: crate::config::default_path(),
            },
        )?;
    } else if !opts.quiet {
        match &loaded.path {
            Some(p) => println!("config file:       {}", p.display()),
            None => println!("config file:       none (defaults)"),
        }
        let c = &loaded.config;
        println!("overwrite passes:  {}", c.hdd_overwrite.passes);
        println!("overwrite pattern: {}", c.hdd_overwrite.pattern.as_str());
        println!("max_batch_files:   {}", c.max_batch_files);
        for n in &loaded.notes {
            println!("note: {n}");
        }
    }
    Ok(0)
}
