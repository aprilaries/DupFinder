use std::io::{self, Write};
use std::path::PathBuf;
use std::process;

use clap::{Parser, ValueEnum};
use dupfinder_core::{
    find_duplicates, plan_deletions, trash_files, KeepStrategy, ProgressEvent, ScanConfig,
    TimeField,
};
use indicatif::{ProgressBar, ProgressStyle};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum KeepArg {
    Oldest,
    Newest,
    ShortestPath,
    Alphabetical,
    Interactive,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TimeFieldArg {
    Modified,
    Created,
}

impl From<TimeFieldArg> for TimeField {
    fn from(v: TimeFieldArg) -> Self {
        match v {
            TimeFieldArg::Modified => TimeField::Modified,
            TimeFieldArg::Created => TimeField::Created,
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "dupfinder",
    version,
    about = "Ultra-fast cross-platform duplicate file finder and safe trash remover"
)]
struct Cli {
    /// One or more folders to scan for duplicate files
    #[arg(required = true)]
    paths: Vec<PathBuf>,

    /// Do not recurse into subdirectories (scan top-level folder only)
    #[arg(long)]
    no_recursive: bool,

    /// Minimum file size to consider (e.g. 1B, 4KB, 10MB, 1GB)
    #[arg(short = 'm', long, default_value = "1B")]
    min_size: String,

    /// Include 0-byte empty files
    #[arg(long)]
    include_empty: bool,

    /// Include hidden files and directories (starting with '.')
    #[arg(long)]
    hidden: bool,

    /// Which duplicate to keep in each group
    #[arg(long, value_enum, default_value_t = KeepArg::Oldest)]
    keep: KeepArg,

    /// Timestamp field used for oldest/newest selection
    #[arg(long, value_enum, default_value_t = TimeFieldArg::Modified)]
    time_field: TimeFieldArg,

    /// Move duplicate files to the OS Trash / Recycle Bin (never permanent delete)
    #[arg(short = 'd', long)]
    delete: bool,

    /// Skip confirmation prompt when moving duplicates to Trash
    #[arg(short = 'y', long)]
    yes: bool,

    /// Perform byte-for-byte verification after BLAKE3 hashing
    #[arg(long)]
    verify: bool,

    /// Output scan results as JSON
    #[arg(long)]
    json: bool,

    /// Number of worker threads (defaults to logical CPU count)
    #[arg(short = 'j', long)]
    threads: Option<usize>,
}

fn parse_size(raw: &str) -> Result<u64, String> {
    let s = raw.trim().to_uppercase();
    let split_idx = s
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(s.len());
    let (num_part, unit_part) = s.split_at(split_idx);
    let num: u64 = num_part
        .parse()
        .map_err(|_| format!("Invalid size number: '{raw}'"))?;
    let mult: u64 = match unit_part.trim() {
        "" | "B" => 1,
        "K" | "KB" | "KIB" => 1024,
        "M" | "MB" | "MIB" => 1024 * 1024,
        "G" | "GB" | "GIB" => 1024 * 1024 * 1024,
        "T" | "TB" | "TIB" => 1024 * 1024 * 1024 * 1024,
        other => return Err(format!("Unknown size unit '{other}' in '{raw}'")),
    };
    num.checked_mul(mult)
        .ok_or_else(|| format!("Size overflow: '{raw}'"))
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.2} {}", UNITS[idx])
    }
}

fn prompt_yes_no(message: &str) -> bool {
    print!("{message} [y/N]: ");
    let _ = io::stdout().flush();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_lowercase().as_str(), "y" | "yes")
}

fn interactive_select(groups: &[dupfinder_core::DuplicateGroup]) -> Vec<PathBuf> {
    let mut to_trash = Vec::new();
    let total = groups.len();

    for (idx, group) in groups.iter().enumerate() {
        println!(
            "\nGroup {}/{} — {} each ({} copies, hash {}..):",
            idx + 1,
            total,
            format_bytes(group.size),
            group.files.len(),
            &group.hash[..12.min(group.hash.len())]
        );

        for (f_idx, f) in group.files.iter().enumerate() {
            println!("  [{}] {}", f_idx + 1, f.path.display());
        }

        print!("Enter number to KEEP (1-{}), [s]kip group, or [q]uit: ", group.files.len());
        let _ = io::stdout().flush();

        let mut input = String::new();
        if io::stdin().read_line(&mut input).is_err() {
            break;
        }
        let trimmed = input.trim().to_lowercase();
        if trimmed == "q" || trimmed == "quit" {
            break;
        }
        if trimmed.is_empty() || trimmed == "s" || trimmed == "skip" {
            continue;
        }
        if let Ok(choice) = trimmed.parse::<usize>() {
            if choice >= 1 && choice <= group.files.len() {
                for (f_idx, f) in group.files.iter().enumerate() {
                    if f_idx + 1 != choice {
                        to_trash.push(f.path.clone());
                    }
                }
            } else {
                println!("Invalid choice; skipping group.");
            }
        } else {
            println!("Invalid input; skipping group.");
        }
    }

    to_trash
}

fn main() {
    let cli = Cli::parse();

    if let Some(n) = cli.threads {
        if n > 0 {
            let _ = rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build_global();
        }
    }

    let min_size = if cli.include_empty {
        0
    } else {
        match parse_size(&cli.min_size) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Error: {e}");
                process::exit(2);
            }
        }
    };

    let config = ScanConfig {
        roots: cli.paths,
        recursive: !cli.no_recursive,
        min_size,
        max_size: None,
        include_hidden: cli.hidden,
        verify_byte_for_byte: cli.verify,
        threads: cli.threads,
    };

    let pb = if cli.json {
        None
    } else {
        let bar = ProgressBar::new_spinner();
        bar.set_style(
            ProgressStyle::default_spinner()
                .template("{spinner:.cyan} {msg}")
                .unwrap(),
        );
        bar.set_message("Scanning files...");
        Some(bar)
    };

    let progress_cb = |ev: ProgressEvent| {
        if let Some(ref bar) = pb {
            match ev {
                ProgressEvent::Traversing { files_seen } => {
                    bar.set_message(format!("Traversing... {files_seen} files seen"));
                    bar.tick();
                }
                ProgressEvent::PartialHashing { completed, total } => {
                    bar.set_message(format!("Partial hashing... {completed}/{total}"));
                    bar.tick();
                }
                ProgressEvent::FullHashing { completed, total } => {
                    bar.set_message(format!("Full BLAKE3 hashing... {completed}/{total}"));
                    bar.tick();
                }
                ProgressEvent::Verifying { completed, total } => {
                    bar.set_message(format!("Byte-for-byte verifying... {completed}/{total}"));
                    bar.tick();
                }
            }
        }
    };

    let result = match find_duplicates(&config, None, Some(&progress_cb)) {
        Ok(res) => res,
        Err(err) => {
            if let Some(bar) = pb {
                bar.finish_and_clear();
            }
            eprintln!("Scan failed: {err}");
            process::exit(1);
        }
    };

    if let Some(bar) = pb {
        bar.finish_and_clear();
    }

    if cli.json && !cli.delete {
        println!("{}", serde_json::to_string_pretty(&result).unwrap());
        return;
    }

    println!(
        "Scanned {} files ({}) in {} ms.",
        result.stats.files_scanned,
        format_bytes(result.stats.total_bytes_scanned),
        result.stats.elapsed_ms
    );

    if result.groups.is_empty() {
        println!("No duplicate files found.");
        return;
    }

    println!(
        "Found {} duplicate groups ({} extra copies, {} reclaimable).",
        result.stats.duplicate_groups,
        result.stats.duplicate_files,
        format_bytes(result.stats.wasted_bytes)
    );

    if matches!(cli.keep, KeepArg::Interactive) {
        if !cli.delete {
            println!("Run with --delete --keep interactive to choose files to move to Trash.");
            return;
        }
        let to_trash = interactive_select(&result.groups);
        if to_trash.is_empty() {
            println!("No files selected for Trash.");
            return;
        }
        if cli.yes
            || prompt_yes_no(&format!(
                "Move {} selected file(s) to Trash?",
                to_trash.len()
            ))
        {
            let report = trash_files(&to_trash);
            println!(
                "Moved {} file(s) to Trash ({} failed).",
                report.trashed.len(),
                report.failed.len()
            );
            for (path, err) in report.failed {
                eprintln!("  Failed: {} ({err})", path.display());
            }
        }
        return;
    }

    let strategy = match cli.keep {
        KeepArg::Oldest => KeepStrategy::Oldest,
        KeepArg::Newest => KeepStrategy::Newest,
        KeepArg::ShortestPath => KeepStrategy::ShortestPath,
        KeepArg::Alphabetical => KeepStrategy::Alphabetical,
        KeepArg::Interactive => unreachable!(),
    };

    let plans = plan_deletions(&result.groups, strategy, cli.time_field.into());

    for (idx, plan) in plans.iter().enumerate() {
        println!(
            "\n[{}/{}] {} each (hash {}..)",
            idx + 1,
            plans.len(),
            format_bytes(plan.size),
            &plan.hash[..12.min(plan.hash.len())]
        );
        println!("  KEEP : {}", plan.keep.path.display());
        for del in &plan.delete {
            println!("  TRASH: {}", del.path.display());
        }
    }

    if !cli.delete {
        println!("\nDry run complete. Re-run with --delete to move the marked files to Trash.");
        return;
    }

    let to_trash: Vec<PathBuf> = plans
        .iter()
        .flat_map(|p| p.delete.iter().map(|f| f.path.clone()))
        .collect();

    if cli.yes
        || prompt_yes_no(&format!(
            "\nMove {} duplicate file(s) ({}) to Trash?",
            to_trash.len(),
            format_bytes(result.stats.wasted_bytes)
        ))
    {
        let report = trash_files(&to_trash);
        println!(
            "Moved {} file(s) to Trash ({} failed).",
            report.trashed.len(),
            report.failed.len()
        );
        for (path, err) in report.failed {
            eprintln!("  Failed: {} ({err})", path.display());
        }
    } else {
        println!("Cancelled. No files were moved to Trash.");
    }
}
