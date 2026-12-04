use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "fileshred",
    author = "r3dg0d",
    version,
    about = "Honest secure-delete — best-effort overwrite with clear modern-storage limitations"
)]
pub struct Cli {
    #[arg(long, global = true)]
    pub json: bool,

    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    #[arg(short, long, global = true)]
    pub quiet: bool,

    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Show what would happen without modifying data
    #[arg(long, global = true)]
    pub dry_run: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Inspect a path's filesystem and storage capabilities (privsec.report/v1 with --json)
    Inspect { path: PathBuf },
    /// Print educational explanation of secure-delete limitations
    Explain,
    /// Best-effort delete of one or more files: preview, one confirmation,
    /// then per-file results (overwrite when meaningful; otherwise refuse or
    /// require acknowledgement). Never recursive.
    Delete {
        /// Files to delete (regular files or, with --unlink-only, symlinks)
        #[arg(required = true, num_args = 1..)]
        paths: Vec<PathBuf>,
        /// Acknowledge that wipe is not guaranteed on this storage (unlink only)
        #[arg(long = "i-understand")]
        i_understand: bool,
        /// Force best-effort overwrite+unlink even when not meaningful (implies understanding)
        #[arg(long)]
        force: bool,
        /// Only unlink; never overwrite
        #[arg(long)]
        unlink_only: bool,
        /// Overwrite passes (default: hdd_overwrite.passes from config, else 3)
        #[arg(long, short = 'n')]
        passes: Option<u32>,
        /// Overwrite pattern (default: hdd_overwrite.pattern from config, else cycle)
        #[arg(long, value_enum)]
        pattern: Option<CliPattern>,
        /// Skip the interactive confirmation (required when not on a terminal)
        #[arg(long, short = 'y')]
        yes: bool,
        /// Also overwrite a file that has other hard links (destroys their content too)
        #[arg(long)]
        allow_hardlinked: bool,
        /// Print the preview as JSON and exit without changing anything (for GUIs)
        #[arg(long)]
        preview_json: bool,
        /// Only proceed if the files still match this token from --preview-json
        #[arg(long, value_name = "TOKEN")]
        confirm_token: Option<String>,
        /// Write progress events as JSON lines to stderr
        #[arg(long)]
        progress_jsonl: bool,
    },
    /// Optional free-space wipe (careful; often ineffective on SSD)
    WipeFreeSpace {
        /// Mountpoint or directory on the target filesystem
        path: PathBuf,
        #[arg(long = "i-understand")]
        i_understand: bool,
        #[arg(long)]
        force: bool,
        /// Skip the interactive confirmation (required when not on a terminal)
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Show the effective configuration (read-only)
    Config,
    /// Print shell completions
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliPattern {
    Cycle,
    Random,
    Zeros,
    RandomThenZero,
}

impl From<CliPattern> for crate::wipe::Pattern {
    fn from(p: CliPattern) -> Self {
        match p {
            CliPattern::Cycle => Self::Cycle,
            CliPattern::Random => Self::Random,
            CliPattern::Zeros => Self::Zeros,
            CliPattern::RandomThenZero => Self::RandomThenZero,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Shell {
    Bash,
    Elvish,
    Fish,
    Powershell,
    Zsh,
}

impl From<Shell> for clap_complete::Shell {
    fn from(s: Shell) -> Self {
        match s {
            Shell::Bash => Self::Bash,
            Shell::Elvish => Self::Elvish,
            Shell::Fish => Self::Fish,
            Shell::Powershell => Self::PowerShell,
            Shell::Zsh => Self::Zsh,
        }
    }
}
