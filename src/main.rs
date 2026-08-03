mod backend;
mod devtools;
mod search;
mod ui;
mod update;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use colored::Colorize;
use crossterm::{
    event::{Event, EventStream, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::io::stdout;
use std::sync::Arc;
use std::time::Duration;

use backend::sudo;
use backend::multi::MultiBackend;
use backend::{detect_available_package_managers, detect_system, Package, PackageManager, System};
use ui::*;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum BackendChoice {
    Auto,
    // System package managers
    Apt,
    Aur,
    Brew,
    Winget,
    Scoop,
    Choco,
    Dnf,
    Pacman,
    Pkg,
    Zypper,
    // Universal package managers
    Flatpak,
    Snap,
    // Language package managers
    Cargo,
    Go,
    Pip,
    Npm,
    Deno,
    Pub,
    // Special
    Dockerhub,
    Zsh,
}

#[derive(Parser)]
#[command(name = "zap")]
#[command(author = "nees")]
// Use the crate version from Cargo.toml so binaries and releases stay in sync
#[command(version = env!("CARGO_PKG_VERSION"))]
#[command(about = "Fast cross-platform package manager")]
#[command(long_about = "zap ⚡ — one interface for every package manager.

Run `zap` with no arguments for live, non-blocking interactive search on your
system's package manager. A leading backend name selects a registry, so
`zap brew install wget` works for every backend (same as -b brew).

EXAMPLES:
  zap                          Live interactive search (auto-detected backend)
  zap npm                      Live search of the npm registry
  zap search ripgrep           Search and print results
  zap cargo search clap        Search crates.io
  zap install ripgrep          Install (auto-detects the right manager)
  zap brew install wget        Install via a specific manager
  zap managers                 List package managers available here

BACKENDS:
  system:    apt aur brew dnf pacman pkg zypper winget scoop choco
  universal: flatpak snap
  language:  cargo go pip npm deno pub")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Auto-accept all prompts
    #[arg(short = 'y', long, global = true)]
    yes: bool,

    /// Registry to search/install from (e.g. npm, cargo, brew); default auto-detects
    #[arg(short, long, value_enum, default_value = "auto", global = true)]
    backend: BackendChoice,

    /// Package names to install directly
    #[arg(trailing_var_arg = true)]
    packages: Vec<String>,
}

#[derive(Subcommand)]
enum Commands {
    /// Search for packages
    #[command(alias = "s")]
    Search {
        /// Search query
        query: String,

        /// Show detailed info for first result
        #[arg(short, long)]
        info: bool,

        /// Open interactive selector for results
        #[arg(short = 'I', long)]
        interactive: bool,
    },

    /// Install packages
    #[command(alias = "i")]
    Install {
        /// Package names to install
        #[arg(required = true)]
        packages: Vec<String>,
    },

    /// Get detailed info about a package
    Info {
        /// Package name
        package: String,
    },

    /// Interactive mode - live search and select packages
    #[command(alias = "int")]
    Interactive,

    /// Update installed packages
    Update,

    /// Show detected system info and available package managers
    System,

    /// List available package managers on this system
    #[command(alias = "pm")]
    Managers,

    /// List packages installed via current backend
    #[command(alias = "ls")]
    List,

    /// Check for zap CLI updates
    #[command(alias = "selfupdate")]
    SelfUpdate,

    /// Show curated developer tools suggestions
    DevTools,

    /// Zsh plugin management
    #[command(subcommand)]
    Zsh(ZshCommands),

    /// Run a Docker container (dockerhub backend)
    Run {
        /// Image name to run
        image: String,
        /// Container name (optional)
        #[arg(short, long)]
        name: Option<String>,
        /// Additional docker run arguments
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ZshCommands {
    /// List available zsh plugins
    Plugins,
    /// Install zsh plugins
    Install {
        /// Plugin names to install
        #[arg(required = true)]
        plugins: Vec<String>,
    },
    /// Search zsh plugins
    Search {
        /// Search query
        query: String,
    },
}

/// Backend names accepted as a leading shorthand: `zap brew install wget`
/// becomes `zap -b brew install wget`, so every backend gets the same CLI
/// (`zap <backend>` alone opens interactive search on that backend).
fn rewrite_backend_shorthand(mut args: Vec<String>) -> Vec<String> {
    const BACKENDS: &[&str] = &[
        "apt", "aur", "brew", "winget", "scoop", "choco", "dnf", "pacman", "pkg", "zypper",
        "flatpak", "snap", "cargo", "go", "pip", "npm", "deno", "pub", "dockerhub", "docker",
    ];
    if let Some(first) = args.get(1) {
        if BACKENDS.contains(&first.as_str()) {
            let backend = if first == "docker" { "dockerhub" } else { first.as_str() };
            args.splice(1..2, ["-b".to_string(), backend.to_string()]);
        }
    }
    args
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse_from(rewrite_backend_shorthand(std::env::args().collect()));
    backend::bootstrap::set_auto_approve(cli.yes);

    // Detect the system and create appropriate backend (only if needed)
    let system = detect_system();

    // Multi-backend auto-detection handles direct installs without a fixed backend.
    let using_multi_backend = matches!(cli.backend, BackendChoice::Auto)
        && (matches!(cli.command.as_ref(), Some(Commands::Install { .. }))
            || (cli.command.is_none() && !cli.packages.is_empty()));

    // Some commands don't need a backend at all; don't fail constructing one
    // (e.g. `zap managers` must work even if the auto backend is unavailable).
    let needs_backend = !using_multi_backend
        && !matches!(
            cli.command.as_ref(),
            Some(Commands::Zsh(_))
                | Some(Commands::Managers)
                | Some(Commands::SelfUpdate)
                | Some(Commands::DevTools)
                | Some(Commands::Run { .. })
        );

    let pm: Option<Arc<dyn PackageManager>> = if needs_backend {
        Some(create_backend(&system, cli.backend)?)
    } else {
        None
    };

    // Determine if we'll need sudo for this operation
    // Install, Update, Interactive mode, and direct package installation require sudo
    let needs_sudo_for_operation = matches!(
        cli.command.as_ref(),
        Some(Commands::Install { .. })
            | Some(Commands::Update)
            | Some(Commands::Interactive)
            | Some(Commands::Search { interactive: true, .. })
    ) || !cli.packages.is_empty();
    
    // Request sudo password early if needed (before any operations that require it)
    // This ensures password is asked once at the start and reused throughout the session
    if needs_sudo_for_operation && sudo::needs_sudo() {
        sudo::ensure_password()?;
    }

    // Are we about to hand the terminal to the full-screen TUI? If so, print no
    // preamble and skip the network update-check — both would either be wiped by
    // the alternate screen or (worse) delay it while stray keystrokes leak to the
    // shell, which looks like "nothing happens".
    let entering_tui = cli.packages.is_empty()
        && matches!(
            cli.command.as_ref(),
            None | Some(Commands::Interactive) | Some(Commands::Search { interactive: true, .. })
        );

    // Check for a newer zap at most once a day, never before the TUI, and never
    // in the way of the actual command.
    let self_update_requested = matches!(cli.command.as_ref(), Some(Commands::SelfUpdate));
    if std::env::var("ZAP_DISABLE_UPDATE_CHECK").is_err()
        && !self_update_requested
        && !entering_tui
        && update_check_is_due()
    {
        let _ = maybe_notify_update().await;
    }

    match cli.command {
        Some(Commands::Search {
            query,
            info,
            interactive,
        }) => {
            let pm = pm.expect("backend");
            let packages = search_packages(&pm, &query, info).await?;

            if interactive && !packages.is_empty() {
                let finder = FuzzyFinder::new(packages);
                let selected = finder.run()?;

                if !selected.is_empty() {
                    install_selected(&pm, selected).await?;
                }
            }
        }

        Some(Commands::Install { packages }) => {
            // Explicit -b installs via that backend; Auto detects per package.
            match pm {
                Some(pm) => install_packages(&pm, packages).await?,
                None => install_packages_multi(packages).await?,
            }
        }

        Some(Commands::Info { package }) => {
            show_package_info(&pm.expect("backend"), &package).await?;
        }

        Some(Commands::Interactive) => {
            interactive_mode(&pm.expect("backend")).await?;
        }

        Some(Commands::Update) => {
            update_packages(&pm.expect("backend")).await?;
        }

        Some(Commands::System) => {
            show_system_info(&system, &pm.expect("backend"));
        }

        Some(Commands::Managers) => {
            show_available_managers();
        }

        Some(Commands::List) => {
            list_installed_packages(&pm.expect("backend"))?;
        }

        Some(Commands::SelfUpdate) => {
            run_self_update().await?;
        }

        Some(Commands::DevTools) => {
            show_devtools();
        }

        Some(Commands::Run { image, name, args }) => {
            let docker = backend::dockerhub::DockerhubBackend::new()?;
            print_info(&format!("Running container from image: {}...", image.cyan()));
            if docker.run_container(&image, name.as_deref(), &args).await? {
                print_success(&format!("Container started from {}", image));
            } else {
                print_error("Failed to start container");
            }
        }

        Some(Commands::Zsh(cmd)) => {
            let zsh_pm: Arc<dyn PackageManager> = Arc::new(backend::zsh::ZshBackend::new()?);
            handle_zsh_command(cmd, &zsh_pm).await?;
        }

        None => {
            // If packages provided directly, install them
            if !cli.packages.is_empty() {
                match pm {
                    Some(pm) => install_packages(&pm, cli.packages).await?,
                    None => install_packages_multi(cli.packages).await?,
                }
            } else {
                interactive_mode(&pm.expect("backend")).await?;
            }
        }
    }

    Ok(())
}

/// True at most once per 24h — tracked by the mtime of a stamp file, so a slow
/// GitHub round-trip doesn't tax every single invocation.
fn update_check_is_due() -> bool {
    let Ok(home) = std::env::var("HOME") else { return false };
    let stamp = std::path::Path::new(&home).join(".cache/zap/update-check");
    let fresh = std::fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .map(|t| t.elapsed().map_or(true, |age| age < Duration::from_secs(24 * 60 * 60)))
        .unwrap_or(false);
    if fresh {
        return false;
    }
    if let Some(dir) = stamp.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&stamp, b"");
    true
}

fn create_backend(system: &System, choice: BackendChoice) -> Result<Arc<dyn PackageManager>> {
    match choice {
        BackendChoice::Auto => create_auto_backend(system),
        BackendChoice::Apt => Ok(Arc::new(backend::apt::AptBackend::new()?)),
        BackendChoice::Aur => Ok(Arc::new(backend::aur::AurBackend::new()?)),
        BackendChoice::Brew => Ok(Arc::new(backend::brew::BrewBackend::new()?)),
        BackendChoice::Winget => Ok(Arc::new(backend::winget::WingetBackend::new()?)),
        BackendChoice::Scoop => Ok(Arc::new(backend::scoop::ScoopBackend::new()?)),
        BackendChoice::Choco => Ok(Arc::new(backend::choco::ChocoBackend::new()?)),
        BackendChoice::Dnf => Ok(Arc::new(backend::dnf::DnfBackend::new()?)),
        BackendChoice::Pacman => Ok(Arc::new(backend::pacman::PacmanBackend::new()?)),
        BackendChoice::Pkg => Ok(Arc::new(backend::pkg::PkgBackend::new()?)),
        BackendChoice::Zypper => Ok(Arc::new(backend::zypper::ZypperBackend::new()?)),
        BackendChoice::Flatpak => Ok(Arc::new(backend::flatpak::FlatpakBackend::new()?)),
        BackendChoice::Snap => Ok(Arc::new(backend::snap::SnapBackend::new()?)),
        BackendChoice::Cargo => Ok(Arc::new(backend::cargo::CargoBackend::new()?)),
        BackendChoice::Go => Ok(Arc::new(backend::go::GoBackend::new()?)),
        BackendChoice::Pip => Ok(Arc::new(backend::pip::PipBackend::new()?)),
        BackendChoice::Npm => Ok(Arc::new(backend::npm::NpmBackend::new()?)),
        BackendChoice::Deno => Ok(Arc::new(backend::deno::DenoBackend::new()?)),
        BackendChoice::Pub => Ok(Arc::new(backend::r#pub::PubBackend::new()?)),
        BackendChoice::Dockerhub => Ok(Arc::new(backend::dockerhub::DockerhubBackend::new()?)),
        BackendChoice::Zsh => Ok(Arc::new(backend::zsh::ZshBackend::new()?)),
    }
}

fn create_auto_backend(system: &System) -> Result<Arc<dyn PackageManager>> {
    match system {
        System::Arch => {
            let backend = backend::aur::AurBackend::new()?;
            Ok(Arc::new(backend))
        }
        System::Debian | System::Ubuntu => {
            let backend = backend::apt::AptBackend::new()?;
            Ok(Arc::new(backend))
        }
        System::Fedora => {
            let backend = backend::dnf::DnfBackend::new()?;
            Ok(Arc::new(backend))
        }
        System::OpenSUSE => {
            let backend = backend::zypper::ZypperBackend::new()?;
            Ok(Arc::new(backend))
        }
        System::FreeBSD => {
            let backend = backend::pkg::PkgBackend::new()?;
            Ok(Arc::new(backend))
        }
        System::MacOS => {
            let backend = backend::brew::BrewBackend::new()?;
            Ok(Arc::new(backend))
        }
        System::Windows => {
            if let Ok(backend) = backend::winget::WingetBackend::new() {
                return Ok(Arc::new(backend));
            }
            if let Ok(backend) = backend::scoop::ScoopBackend::new() {
                return Ok(Arc::new(backend));
            }
            if let Ok(backend) = backend::choco::ChocoBackend::new() {
                return Ok(Arc::new(backend));
            }
            // Fall back to language package managers
            if let Ok(backend) = backend::cargo::CargoBackend::new() {
                return Ok(Arc::new(backend));
            }
            if let Ok(backend) = backend::pip::PipBackend::new() {
                return Ok(Arc::new(backend));
            }
            if let Ok(backend) = backend::go::GoBackend::new() {
                return Ok(Arc::new(backend));
            }
            if let Ok(backend) = backend::npm::NpmBackend::new() {
                return Ok(Arc::new(backend));
            }
            anyhow::bail!(
                "No supported package manager found for Windows. Use -b to specify a backend (winget, scoop, choco, cargo, pip, go, npm)."
            );
        }
        System::Unknown(name) => {
            anyhow::bail!(
                "Unsupported system: {}. Use -b to specify a backend. Supported backends:\n\
                 System: apt, aur, brew, dnf, pacman, pkg, zypper\n\
                 Universal: flatpak, snap\n\
                 Language: cargo, go, pip, npm",
                name
            );
        }
    }
}

fn show_system_info(system: &System, pm: &Arc<dyn PackageManager>) {
    println!();
    println!("{}", "System Information".cyan().bold());
    println!("{}", "=".repeat(40).bright_black());
    println!("Detected OS: {:?}", system);
    println!("Package Manager: {}", pm.name());
    println!("Backend ID: {}", pm.id());
    println!();

    if let Ok(installed) = pm.list_installed() {
        println!(
            "Installed packages: {}",
            installed.len().to_string().green()
        );
    }
    println!();

    // Show available package managers
    show_available_managers();
}

fn show_available_managers() {
    let available = detect_available_package_managers();

    println!();
    println!("{}", "Available Package Managers".cyan().bold());
    println!("{}", "=".repeat(40).bright_black());

    // System package managers
    println!("\n{}", "System:".yellow());
    for pm in [
        "pacman", "aur", "apt", "dnf", "zypper", "pkg", "brew", "winget", "scoop", "choco",
    ] {
        if available.contains(&pm) {
            println!("  {} {}", "✓".green(), pm);
        }
    }

    // Universal package managers
    println!("\n{}", "Universal:".yellow());
    for pm in ["flatpak", "snap"] {
        if available.contains(&pm) {
            println!("  {} {}", "✓".green(), pm);
        }
    }

    // Language package managers
    println!("\n{}", "Language:".yellow());
    for pm in ["pip", "cargo", "go", "npm"] {
        if available.contains(&pm) {
            println!("  {} {}", "✓".green(), pm);
        }
    }

    println!();
    println!(
        "{}",
        "Use -b <backend> to select a specific package manager".bright_black()
    );
    println!();
}

fn list_installed_packages(pm: &Arc<dyn PackageManager>) -> Result<()> {
    let installed = pm.list_installed()?;

    println!();
    println!("{}", "Installed Packages".cyan().bold());
    println!("{}", "=".repeat(40).bright_black());

    if installed.is_empty() {
        println!(
            "{} {}",
            "-->".green(),
            "No packages recorded by this backend."
        );
    } else {
        for (name, version) in installed {
            println!(
                "  {} {} {}",
                "•".bright_black(),
                name.cyan().bold(),
                version.green()
            );
        }
    }
    println!();

    Ok(())
}

async fn maybe_notify_update() -> Result<()> {
    if let Some(release) = update::fetch_newer_release(env!("CARGO_PKG_VERSION")).await? {
        update::print_update_message(&release);
        println!(
            "{}",
            "Set ZAP_DISABLE_UPDATE_CHECK=1 to disable automatic checks.".bright_black()
        );
    }
    Ok(())
}

async fn run_self_update() -> Result<()> {
    match update::fetch_newer_release(env!("CARGO_PKG_VERSION")).await {
        Ok(Some(release)) => {
            update::print_update_message(&release);
        }
        Ok(None) => {
            print_success("zap is already up to date!");
        }
        Err(err) => {
            print_warning(&format!("Failed to check for zap updates: {}", err));
        }
    }
    Ok(())
}

fn show_devtools() {
    println!();
    println!("{}", "Popular Developer Tools".cyan().bold());
    println!("{}", "=".repeat(60).bright_black());
    println!();

    let tools = devtools::DevTools::all_tools();
    let mut by_category: std::collections::HashMap<&str, Vec<_>> = std::collections::HashMap::new();

    for tool in &tools {
        by_category
            .entry(tool.category)
            .or_insert_with(Vec::new)
            .push(tool);
    }

    let categories = [
        "Editor",
        "Terminal",
        "Version Control",
        "Build Tools",
        "Utilities",
        "Database",
        "Container",
        "Networking",
    ];

    for category in &categories {
        if let Some(tools) = by_category.get(category) {
            println!("{}", format!("{}:", category).yellow().bold());
            for tool in tools {
                println!(
                    "  {} {} {}",
                    "•".green(),
                    tool.name.cyan().bold(),
                    tool.description.bright_black()
                );
            }
            println!();
        }
    }

    println!();
    println!(
        "{}",
        "Tip: Type 'zap' or 'zap -b <backend>' to search interactively with autocomplete suggestions!"
            .bright_black()
    );
    println!();
}

async fn search_packages(
    pm: &Arc<dyn PackageManager>,
    query: &str,
    show_info: bool,
) -> Result<Vec<Package>> {
    print_info(&format!("Searching for '{}'...", query.cyan()));

    let packages = search::rank(query, pm.search(query).await?);

    if packages.is_empty() {
        print_warning(&format!("No packages found for '{}'", query));
        return Ok(vec![]);
    }

    print_search_results(&packages, pm.name());

    if show_info && !packages.is_empty() {
        print_package_details(&packages[0]);
    }

    Ok(packages)
}

async fn install_packages(pm: &Arc<dyn PackageManager>, package_names: Vec<String>) -> Result<()> {
    if package_names.is_empty() {
        print_warning("No packages specified");
        return Ok(());
    }

    // Resolve names to full package records (AUR needs the metadata to build).
    let refs: Vec<&str> = package_names.iter().map(|s| s.as_str()).collect();
    let packages = pm.info(&refs).await?;

    if packages.is_empty() {
        print_warning("No packages found");
        return Ok(());
    }

    // Check which packages weren't found
    let found_names: Vec<_> = packages.iter().map(|p| p.name.as_str()).collect();
    for name in &package_names {
        if !found_names.contains(&name.as_str()) {
            print_warning(&format!("Package '{}' not found", name));
        }
    }

    install_selected(pm, packages).await
}

async fn install_selected(pm: &Arc<dyn PackageManager>, packages: Vec<Package>) -> Result<()> {
    let names: Vec<String> = packages
        .iter()
        .map(|p| {
            let tag = if p.installed { " (reinstall)" } else { "" };
            format!("{} {}{}", p.name.cyan().bold(), p.version.green(), tag.bright_black())
        })
        .collect();
    println!("{} installing {}", "→".magenta().bold(), names.join(", "));

    let results = pm.install(&packages).await?;
    print_install_summary(&results);

    Ok(())
}

async fn show_package_info(pm: &Arc<dyn PackageManager>, package: &str) -> Result<()> {
    let results = pm.info(&[package]).await?;

    if let Some(pkg) = results.into_iter().next() {
        print_package_details(&pkg);
    } else {
        print_error(&format!("Package '{}' not found", package));
    }

    Ok(())
}

/// Live, non-blocking interactive search.
///
/// `pm.search()` never runs on the render loop: each debounced query is spawned
/// as its own task and its ranked results are delivered over a channel. The
/// debounce is a real deadline (`sleep_until`), so a search fires exactly once
/// the user pauses — and a result is applied only if it is newer than what's on
/// screen *and* still matches the current query, so slow responses for old
/// prefixes can never clobber what you're typing now.
async fn interactive_mode(pm: &Arc<dyn PackageManager>) -> Result<()> {
    use futures::StreamExt;
    use tokio::sync::mpsc;
    use tokio::time::{sleep_until, Instant};

    enable_raw_mode()?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

    let mut searcher = LiveSearcher::new(pm.name());
    searcher.show_suggestions(devtools::DevTools::to_packages(devtools::DevTools::popular()));

    type SearchMsg = (u64, String, std::result::Result<Vec<Package>, String>);
    let (tx, mut rx) = mpsc::unbounded_channel::<SearchMsg>();
    let mut events = EventStream::new();
    // Only animates the spinner; searches are fired by the debounce deadline.
    let mut tick = tokio::time::interval(Duration::from_millis(80));

    let debounce = Duration::from_millis(150);
    let mut launched: u64 = 0; // id of the most recent query dispatched
    let mut applied: u64 = 0; // id of the newest results shown
    let mut deadline: Option<Instant> = None; // when the pending query fires

    let selection: Option<Vec<Package>> = loop {
        terminal.draw(|f| searcher.render(f))?;

        tokio::select! {
            maybe_event = events.next() => {
                let Some(Ok(Event::Key(key))) = maybe_event else { continue };
                if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                    continue; // ignore key-release events (Windows)
                }
                let before = searcher.get_query().to_string();
                let action = searcher.handle_key(key);
                match action {
                    Some(SearchAction::Quit) => break None,
                    Some(SearchAction::Install(pkgs)) => break Some(pkgs),
                    None => {}
                }
                let after = searcher.get_query().to_string();
                if after != before {
                    if after.len() >= 2 {
                        deadline = Some(Instant::now() + debounce);
                        searcher.set_loading(true);
                    } else {
                        deadline = None;
                        searcher.set_loading(false);
                        let sugg = if after.is_empty() {
                            devtools::DevTools::popular()
                        } else {
                            devtools::DevTools::search(&after)
                        };
                        searcher.show_suggestions(devtools::DevTools::to_packages(sugg));
                    }
                }
            }
            Some((gen, query, res)) = rx.recv() => {
                if gen > applied && query == searcher.get_query() {
                    applied = gen;
                    match res {
                        Ok(pkgs) => searcher.set_results(pkgs),
                        Err(err) => searcher.set_error(err),
                    }
                }
                if gen == launched && deadline.is_none() {
                    searcher.set_loading(false);
                }
            }
            _ = tick.tick(), if searcher.is_loading() => {
                searcher.tick_spinner();
            }
            _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                deadline = None;
                launched += 1;
                let gen = launched;
                let query = searcher.get_query().to_string();
                let pm = Arc::clone(pm);
                let tx = tx.clone();
                tokio::spawn(async move {
                    let res = pm
                        .search(&query)
                        .await
                        .map(|pkgs| search::rank(&query, pkgs))
                        .map_err(|e| e.to_string());
                    let _ = tx.send((gen, query, res));
                });
            }
        }
    };

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;

    if let Some(packages) = selection {
        if !packages.is_empty() {
            install_selected(pm, packages).await?;
        }
    }

    Ok(())
}

async fn update_packages(pm: &Arc<dyn PackageManager>) -> Result<()> {
    print_info("Checking for updates...");

    let updates = pm.check_updates().await?;

    if updates.is_empty() {
        print_success("All packages are up to date!");
        return Ok(());
    }

    println!();
    println!(
        "{} updates available:",
        updates.len().to_string().cyan().bold()
    );
    for pkg in &updates {
        println!(
            "  {} {} -> {}",
            pkg.name.cyan(),
            "(current)".bright_black(),
            pkg.version.green()
        );
    }
    println!();

    let results = pm.update(&updates).await?;
    print_install_summary(&results);

    Ok(())
}

/// Install packages using multi-backend auto-detection
async fn install_packages_multi(package_names: Vec<String>) -> Result<()> {
    if package_names.is_empty() {
        print_warning("No packages specified");
        return Ok(());
    }

    let multi = MultiBackend::new()
        .context("Failed to initialize multi-backend. Make sure at least one package manager is available.")?;

    let results = multi.install_auto(package_names).await?;

    print_install_summary(&results);

    Ok(())
}

/// Handle zsh subcommands
async fn handle_zsh_command(cmd: ZshCommands, pm: &Arc<dyn PackageManager>) -> Result<()> {
    match cmd {
        ZshCommands::Plugins => {
            // List popular zsh plugins
            let popular_plugins = vec![
                "ohmyzsh/ohmyzsh",
                "zsh-users/zsh-autosuggestions",
                "zsh-users/zsh-syntax-highlighting",
                "zsh-users/zsh-completions",
                "romkatv/powerlevel10k",
                "agkozak/zsh-z",
                "Aloxaf/fzf-tab",
                "zdharma-continuum/fast-syntax-highlighting",
                "marlonrichert/zsh-autocomplete",
                "zsh-users/zsh-history-substring-search",
            ];
            
            println!();
            println!("{}", "Popular Zsh Plugins".cyan().bold());
            println!("{}", "=".repeat(50).bright_black());
            println!();
            
            // Create zsh backend to access verification methods
            let zsh_backend = backend::zsh::ZshBackend::new()?;
            
            // Show loading spinner
            use indicatif::{ProgressBar, ProgressStyle};
            let pb = ProgressBar::new(popular_plugins.len() as u64);
            pb.set_style(
                ProgressStyle::default_spinner()
                    .template("{spinner:.green} Verifying plugins... ({pos}/{len})")
                    .unwrap()
            );
            
            let mut valid_plugins = Vec::new();
            
            // Verify each plugin exists and get its info
            use std::io::Write;
            for plugin in popular_plugins {
                print!("  {} Checking {}...\r", "⏳".yellow(), plugin);
                std::io::stdout().flush().ok();
                
                if let Ok(Some(pkg)) = zsh_backend.get_repo_info(plugin).await {
                    valid_plugins.push(pkg);
                }
                
                pb.inc(1);
            }
            
            pb.finish_and_clear();
            println!(); // Clear the last status line
            
            if valid_plugins.is_empty() {
                print_warning("No valid plugins found");
                return Ok(());
            }
            
            // Sort by popularity (stars)
            valid_plugins.sort_by(|a, b| b.popularity.partial_cmp(&a.popularity).unwrap_or(std::cmp::Ordering::Equal));
            
            // Display valid plugins with installation status
            for pkg in &valid_plugins {
                let status = if pkg.installed {
                    " [installed]".green()
                } else {
                    "".normal()
                };
                
                let desc = pkg.description.as_ref()
                    .map(|d| format!(" - {}", d))
                    .unwrap_or_default();
                
                println!(
                    "  {} {}{}{}",
                    "•".green(),
                    pkg.name.cyan().bold(),
                    status,
                    desc.bright_black()
                );
            }
            
            println!();
            println!("{}", "Install with: zap zsh install <plugin-name>".bright_black());
            println!();
        }
        ZshCommands::Install { plugins } => {
            install_packages(pm, plugins).await?;
        }
        ZshCommands::Search { query } => {
            let _packages = search_packages(pm, &query, false).await?;
        }
    }
    Ok(())
}
