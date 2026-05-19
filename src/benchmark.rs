use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::core::{
    context::{BudgetPreset, ContextEngine, ContextReport, PromptSettings},
    facts::ConversationFacts,
    state::ConversationItem,
};

static BENCHMARK_CWD_LOCK: Mutex<()> = Mutex::new(());

pub fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("preview") => run_preview(&args[1..]),
        Some("help") | None => {
            print_help();
            Ok(())
        }
        Some(command) => Err(anyhow!("unknown benchmark command `{command}`")),
    }
}

fn run_preview(args: &[String]) -> Result<()> {
    let options = PreviewOptions::parse(args)?;
    let tasks = load_tasks(&options.tasks)?;
    let presets = options.presets();

    if let Some(parent) = options.output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }

    let output: Box<dyn Write> = if options.stdout {
        Box::new(io::stdout())
    } else {
        Box::new(
            fs::File::create(&options.output)
                .with_context(|| format!("failed to create {}", options.output.display()))?,
        )
    };

    write_preview_records(output, &tasks, &presets)
}

fn write_preview_records(
    mut output: Box<dyn Write>,
    tasks: &[BenchmarkTask],
    presets: &[BudgetPreset],
) -> Result<()> {
    for task in tasks {
        for preset in presets {
            let record = preview_task(task, *preset)?;
            serde_json::to_writer(&mut output, &record).context("failed to serialize preview")?;
            output.write_all(b"\n").context("failed to write preview")?;
        }
    }

    Ok(())
}

fn preview_task(task: &BenchmarkTask, preset: BudgetPreset) -> Result<BenchmarkPreviewRecord> {
    let _guard = BENCHMARK_CWD_LOCK
        .lock()
        .map_err(|_| anyhow!("benchmark cwd lock was poisoned"))?;
    let repo = prepare_fixture_repo(task)?;
    let original_dir = env::current_dir().context("failed to read current directory")?;
    env::set_current_dir(&repo).with_context(|| format!("failed to enter {}", repo.display()))?;

    let result = preview_task_in_current_dir(task, preset);

    env::set_current_dir(&original_dir)
        .with_context(|| format!("failed to restore {}", original_dir.display()))?;
    result
}

fn preview_task_in_current_dir(
    task: &BenchmarkTask,
    preset: BudgetPreset,
) -> Result<BenchmarkPreviewRecord> {
    let settings = settings_for_preset(preset);
    let facts = ConversationFacts::extract(&task.seed_transcript);
    let report = ContextEngine::with_settings(settings).preview_context(
        task.prompt.clone(),
        &task.compacted_context,
        &task.seed_transcript,
        &facts,
    )?;

    Ok(BenchmarkPreviewRecord {
        tool: "harness".to_owned(),
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
        task_id: task.id.clone(),
        task_name: task.name.clone(),
        scenario: task.scenario.clone(),
        repo: task.repo.clone(),
        run_id: run_id(task, preset),
        preset: preset.as_str().to_owned(),
        input_tokens_exact: None,
        input_tokens_estimated: report.input_tokens,
        output_tokens: None,
        total_cost_usd: None,
        success: None,
        manual_interventions: 0,
        elapsed_seconds: None,
        notes: task.notes.clone(),
        success_checks: task.success_checks.clone(),
        expected_files: task.expected_files.clone(),
        expected_commands: task.expected_commands.clone(),
        report,
    })
}

fn settings_for_preset(preset: BudgetPreset) -> PromptSettings {
    let mut settings = PromptSettings {
        budget_preset: preset,
        cheap_mode: preset == BudgetPreset::Cheap,
        ..PromptSettings::default()
    };

    match preset {
        BudgetPreset::Cheap => {
            settings.caveman_mode = true;
            settings.dsl_mode = true;
            settings.girlfriend_mode = false;
            settings.max_context_chars = 12_000;
        }
        BudgetPreset::Balanced => {
            settings.max_context_chars = 16_000;
        }
        BudgetPreset::Thorough => {
            settings.max_context_chars = 32_000;
        }
    }

    settings
}

fn load_tasks(path: &Path) -> Result<Vec<BenchmarkTask>> {
    let mut files = Vec::new();
    collect_json_files(path, &mut files)?;
    files.sort();

    let mut tasks = Vec::new();
    for file in files {
        let contents = fs::read_to_string(&file)
            .with_context(|| format!("failed to read task {}", file.display()))?;
        let mut task: BenchmarkTask = serde_json::from_str(&contents)
            .with_context(|| format!("failed to parse task {}", file.display()))?;
        task.source = Some(file);
        tasks.push(task);
    }

    if tasks.is_empty() {
        return Err(anyhow!(
            "no benchmark task JSON files found in {}",
            path.display()
        ));
    }

    Ok(tasks)
}

fn collect_json_files(path: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
    if path.is_file() {
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            output.push(path.to_path_buf());
        }
        return Ok(());
    }

    for entry in fs::read_dir(path).with_context(|| format!("failed to read {}", path.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_json_files(&path, output)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            output.push(path);
        }
    }

    Ok(())
}

fn prepare_fixture_repo(task: &BenchmarkTask) -> Result<PathBuf> {
    let fixture = PathBuf::from("benchmarks")
        .join("fixtures")
        .join(&task.repo);
    if !fixture.is_dir() {
        return Err(anyhow!(
            "fixture repo does not exist: {}",
            fixture.display()
        ));
    }

    let work_dir = PathBuf::from("target").join("benchmark-work").join(format!(
        "{}-{}",
        safe_path_component(&task.id),
        unique_suffix()
    ));
    if work_dir.exists() {
        fs::remove_dir_all(&work_dir)
            .with_context(|| format!("failed to clean {}", work_dir.display()))?;
    }
    copy_dir(&fixture, &work_dir)?;
    initialize_git_repo(&work_dir)?;

    if let Some(diff_patch) = &task.diff_patch {
        apply_fixture_patch(&work_dir, diff_patch)?;
    }

    Ok(work_dir)
}

fn copy_dir(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)
        .with_context(|| format!("failed to create {}", destination.display()))?;

    for entry in
        fs::read_dir(source).with_context(|| format!("failed to read {}", source.display()))?
    {
        let entry = entry?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            if entry.file_name() == ".git" {
                continue;
            }
            copy_dir(&source_path, &destination_path)?;
        } else {
            fs::copy(&source_path, &destination_path).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    source_path.display(),
                    destination_path.display()
                )
            })?;
        }
    }

    Ok(())
}

fn initialize_git_repo(work_dir: &Path) -> Result<()> {
    run_git(work_dir, ["init"])?;
    run_git(work_dir, ["config", "user.email", "bench@example.invalid"])?;
    run_git(work_dir, ["config", "user.name", "Harness Benchmark"])?;
    run_git(work_dir, ["add", "."])?;
    run_git(work_dir, ["commit", "-m", "benchmark baseline"])?;
    Ok(())
}

fn apply_fixture_patch(work_dir: &Path, diff_patch: &str) -> Result<()> {
    let patch_path = validate_relative_path(diff_patch)?;
    let patch_path = work_dir.join(patch_path);
    let patch = fs::read_to_string(&patch_path)
        .with_context(|| format!("failed to read diff patch {}", patch_path.display()))?;

    let mut child = Command::new("git")
        .args(["apply", "--whitespace=nowarn", "-"])
        .current_dir(work_dir)
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("failed to start git apply")?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("failed to open git apply stdin"))?;
    stdin
        .write_all(patch.as_bytes())
        .context("failed to send fixture patch")?;
    drop(stdin);

    let output = child
        .wait_with_output()
        .context("failed to run git apply")?;
    if !output.status.success() {
        return Err(anyhow!(
            "fixture patch failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(())
}

fn run_git<const N: usize>(work_dir: &Path, args: [&str; N]) -> Result<()> {
    let output = Command::new("git")
        .args(args)
        .current_dir(work_dir)
        .output()
        .context("failed to run git")?;
    if !output.status.success() {
        return Err(anyhow!(
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(anyhow!("path must be fixture-relative"));
    }
    Ok(path.to_path_buf())
}

fn safe_path_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect()
}

fn run_id(task: &BenchmarkTask, preset: BudgetPreset) -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    format!("{}-{}-{timestamp}", task.id, preset.as_str())
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{}-{nanos}", std::process::id())
}

fn print_help() {
    println!(
        "Usage:\n  harness benchmark preview [--tasks benchmarks/tasks] [--preset all|cheap|balanced|thorough] [--out benchmarks/results/harness-preview.jsonl]\n\nUse --stdout to write JSONL to stdout instead of a file."
    );
}

#[derive(Debug)]
struct PreviewOptions {
    tasks: PathBuf,
    output: PathBuf,
    preset: PresetSelection,
    stdout: bool,
}

impl PreviewOptions {
    fn parse(args: &[String]) -> Result<Self> {
        let mut options = Self {
            tasks: PathBuf::from("benchmarks/tasks"),
            output: PathBuf::from("benchmarks/results/harness-preview.jsonl"),
            preset: PresetSelection::All,
            stdout: false,
        };
        let mut index = 0;
        while index < args.len() {
            match args[index].as_str() {
                "--tasks" => {
                    index += 1;
                    options.tasks = PathBuf::from(
                        args.get(index)
                            .ok_or_else(|| anyhow!("--tasks requires a path"))?,
                    );
                }
                "--out" => {
                    index += 1;
                    options.output = PathBuf::from(
                        args.get(index)
                            .ok_or_else(|| anyhow!("--out requires a path"))?,
                    );
                }
                "--preset" => {
                    index += 1;
                    options.preset = parse_preset_selection(
                        args.get(index)
                            .ok_or_else(|| anyhow!("--preset requires a value"))?,
                    )?;
                }
                "--stdout" => {
                    options.stdout = true;
                }
                other => return Err(anyhow!("unknown preview option `{other}`")),
            }
            index += 1;
        }
        Ok(options)
    }

    fn presets(&self) -> Vec<BudgetPreset> {
        match self.preset {
            PresetSelection::All => vec![
                BudgetPreset::Cheap,
                BudgetPreset::Balanced,
                BudgetPreset::Thorough,
            ],
            PresetSelection::One(preset) => vec![preset],
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum PresetSelection {
    All,
    One(BudgetPreset),
}

fn parse_preset_selection(value: &str) -> Result<PresetSelection> {
    match value {
        "all" => Ok(PresetSelection::All),
        "cheap" => Ok(PresetSelection::One(BudgetPreset::Cheap)),
        "balanced" => Ok(PresetSelection::One(BudgetPreset::Balanced)),
        "thorough" => Ok(PresetSelection::One(BudgetPreset::Thorough)),
        _ => Err(anyhow!("preset must be all, cheap, balanced, or thorough")),
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct BenchmarkTask {
    id: String,
    name: String,
    scenario: String,
    repo: String,
    prompt: String,
    expected_files: Vec<String>,
    expected_commands: Vec<String>,
    success_checks: Vec<String>,
    notes: String,
    seed_transcript: Vec<ConversationItem>,
    compacted_context: String,
    diff_patch: Option<String>,
    #[serde(skip)]
    source: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct BenchmarkPreviewRecord {
    tool: String,
    tool_version: String,
    task_id: String,
    task_name: String,
    scenario: String,
    repo: String,
    run_id: String,
    preset: String,
    input_tokens_exact: Option<usize>,
    input_tokens_estimated: usize,
    output_tokens: Option<usize>,
    total_cost_usd: Option<f64>,
    success: Option<bool>,
    manual_interventions: usize,
    elapsed_seconds: Option<f64>,
    notes: String,
    success_checks: Vec<String>,
    expected_files: Vec<String>,
    expected_commands: Vec<String>,
    report: ContextReport,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_tasks_parse() {
        let tasks = load_tasks(Path::new("benchmarks/tasks")).unwrap();
        assert!(tasks.len() >= 15);
        assert!(tasks.iter().all(|task| !task.id.is_empty()));
        assert!(tasks.iter().all(|task| !task.prompt.is_empty()));
    }

    #[test]
    fn fixture_paths_are_relative_and_exist() {
        let tasks = load_tasks(Path::new("benchmarks/tasks")).unwrap();
        for task in tasks {
            assert!(Path::new(&task.repo).is_relative());
            let fixture = Path::new("benchmarks/fixtures").join(&task.repo);
            assert!(fixture.is_dir(), "missing fixture {}", fixture.display());
        }
    }

    #[test]
    fn harness_preview_emits_context_report() {
        let tasks = load_tasks(Path::new("benchmarks/tasks")).unwrap();
        let task = tasks
            .iter()
            .find(|task| task.id == "small-patch-rust-add")
            .unwrap();

        let record = preview_task(task, BudgetPreset::Balanced).unwrap();

        assert_eq!(record.tool, "harness");
        assert!(record.input_tokens_estimated > 0);
        assert!(!record.report.loaded_skills.is_empty());
    }

    #[test]
    fn long_history_preview_drops_older_turns() {
        let tasks = load_tasks(Path::new("benchmarks/tasks")).unwrap();
        let task = tasks
            .iter()
            .find(|task| task.id == "long-history-rust-followup")
            .unwrap();

        let record = preview_task(task, BudgetPreset::Cheap).unwrap();

        assert!(record.report.raw_recent_turns > record.report.included_recent_turns);
        assert!(record.report.facts_chars > 0);
    }
}
