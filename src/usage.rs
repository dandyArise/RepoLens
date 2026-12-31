use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::pathing::{canonical_utf8, root_key};
use crate::registry;

/// Disables usage logging when set to `0`, `off` or `false`.
pub const USAGE_ENV: &str = "REPOLENS_USAGE";

pub const ESTIMATE_NOTE: &str = "Estimates only: tokens = bytes / 4. \"Without RepoLens\" is a modeled \
baseline (whole file for read/outline/deps, equivalent grep output for search/symbol/word/rdeps, \
file list for tree), not a measurement of what an agent would really have done.";

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum GainFormat {
    Text,
    Json,
}

#[derive(Debug, Serialize)]
pub struct UsageEvent {
    v: u8,
    ts: String,
    session: String,
    session_source: String,
    cmd: String,
    mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parser: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    savings_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline: Option<String>,
    bytes_raw: usize,
    bytes_out: usize,
    tokens_raw_est: usize,
    tokens_out_est: usize,
    tokens_saved_est: usize,
}

#[derive(Debug)]
pub struct UsageInput<'a> {
    /// Tool name without the `repolens_` prefix (`read`, `search`, ...).
    pub cmd: &'a str,
    /// `cli` or `mcp`.
    pub mode: &'a str,
    pub file: Option<&'a Utf8Path>,
    pub level: Option<&'a str>,
    pub parser: Option<&'a str>,
    pub fallback: Option<bool>,
    pub savings_source: Option<&'a str>,
    /// How `bytes_raw` was modeled: `full_file`, `grep_equivalent`, `file_list` or `none`.
    pub baseline: Option<&'a str>,
    /// Bytes an agent would have received without RepoLens (estimate).
    pub bytes_raw: usize,
    /// Bytes RepoLens actually returned.
    pub bytes_out: usize,
}

#[derive(Debug, Deserialize)]
struct UsageRecord {
    #[serde(default)]
    ts: String,
    #[serde(default)]
    cmd: String,
    #[serde(default)]
    mode: String,
    level: Option<String>,
    parser: Option<String>,
    fallback: Option<bool>,
    savings_source: Option<String>,
    #[serde(default)]
    baseline: Option<String>,
    #[serde(default)]
    bytes_raw: usize,
    #[serde(default)]
    bytes_out: usize,
    #[serde(default)]
    tokens_raw_est: usize,
    #[serde(default)]
    tokens_out_est: usize,
    #[serde(default)]
    tokens_saved_est: usize,
    /// Filled in when reading logs, not stored.
    #[serde(skip)]
    project: String,
}

#[derive(Debug, Serialize, Default, Clone)]
struct GainBucket {
    events: usize,
    bytes_raw: usize,
    bytes_out: usize,
    tokens_raw_est: usize,
    tokens_out_est: usize,
    tokens_saved_est: usize,
    reduction_ratio: f64,
}

#[derive(Debug, Serialize)]
struct GainReport {
    period: String,
    generated_at: String,
    estimate_note: &'static str,
    events: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    projects: Vec<String>,
    by_tool: BTreeMap<String, GainBucket>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    by_project: BTreeMap<String, GainBucket>,
    by_mode: BTreeMap<String, GainBucket>,
    by_level: BTreeMap<String, GainBucket>,
    by_parser: BTreeMap<String, GainBucket>,
    by_savings_source: BTreeMap<String, GainBucket>,
    by_baseline: BTreeMap<String, GainBucket>,
    total: GainBucket,
}

pub struct GainOptions<'a> {
    pub root: &'a Path,
    pub all: bool,
    pub since: Option<&'a str>,
    pub format: GainFormat,
}

pub fn usage_enabled() -> bool {
    !matches!(
        std::env::var(USAGE_ENV)
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Ok("0" | "off" | "false" | "no")
    )
}

pub fn log_usage(root: &Utf8Path, input: UsageInput<'_>) {
    if !usage_enabled() {
        return;
    }
    let _ = try_log_usage(root, input);
}

pub fn print_gain(options: &GainOptions<'_>) -> Result<()> {
    let since_secs = options.since.map(parse_since).transpose()?;
    let roots = if options.all {
        let mut roots = known_project_roots();
        if let Ok(root) = canonical_utf8(options.root)
            && root.join(".repolens").join("usage.jsonl").exists()
        {
            roots.push(root.into_std_path_buf());
        }
        dedupe_roots(roots)
    } else {
        vec![canonical_utf8(options.root)?.into_std_path_buf()]
    };

    let mut records = Vec::new();
    let mut projects = Vec::new();
    for root in &roots {
        let Ok(root) = Utf8PathBuf::from_path_buf(root.clone()) else {
            continue;
        };
        let before = records.len();
        read_usage_records(&usage_path(&root), root.as_str(), &mut records)?;
        if records.len() > before {
            projects.push(root.to_string());
        }
    }
    if let Some(since) = since_secs {
        let cutoff = unix_now_i64() - since as i64;
        records.retain(|record| parse_utc(&record.ts).is_some_and(|ts| ts >= cutoff));
    }

    if records.is_empty() {
        println!("No usage data found. Run some commands first.");
        return Ok(());
    }

    let mut report = build_gain_report(&records);
    report.period = match options.since {
        Some(since) => format!("last {since}"),
        None => "all".to_string(),
    };
    if options.all {
        report.projects = projects;
    } else {
        report.by_project.clear();
    }
    match options.format {
        GainFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        GainFormat::Text => print_gain_text(&report, options.all),
    }
    Ok(())
}

fn read_usage_records(
    path: &Utf8Path,
    project: &str,
    records: &mut Vec<UsageRecord>,
) -> Result<()> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("failed to read {path}")),
    };
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(mut record) = serde_json::from_str::<UsageRecord>(&line) {
            record.project = project.to_owned();
            records.push(record);
        }
    }
    Ok(())
}

/// Every project RepoLens knows about: the registry plus agent configs.
fn known_project_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(registry) = registry::load(&registry::default_registry_path()) {
        roots.extend(
            registry
                .projects
                .values()
                .map(|entry| PathBuf::from(&entry.root)),
        );
    }
    roots.extend(crate::doctor::configured_roots(
        &crate::doctor::DoctorPaths::default(),
    ));
    roots
}

fn dedupe_roots(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    roots
        .into_iter()
        .filter_map(|root| dunce::canonicalize(&root).ok())
        .filter(|root| seen.insert(root_key(&root.to_string_lossy())))
        .collect()
}

fn try_log_usage(root: &Utf8Path, input: UsageInput<'_>) -> Result<()> {
    let dir = root.join(".repolens");
    fs::create_dir_all(&dir)?;
    let (session, session_source) = resolve_session(&dir);
    let bytes_raw = input.bytes_raw;
    let bytes_out = input.bytes_out;
    let tokens_raw_est = estimate_tokens(bytes_raw);
    let tokens_out_est = estimate_tokens(bytes_out);
    let event = UsageEvent {
        v: 2,
        ts: utc_now(),
        session,
        session_source,
        cmd: input.cmd.to_string(),
        mode: input.mode.to_string(),
        file: input.file.map(|path| path.as_str().replace('\\', "/")),
        level: input.level.map(str::to_string),
        parser: input.parser.map(str::to_string),
        fallback: input.fallback,
        savings_source: input.savings_source.map(str::to_string),
        baseline: input.baseline.map(str::to_string),
        bytes_raw,
        bytes_out,
        tokens_raw_est,
        tokens_out_est,
        tokens_saved_est: tokens_raw_est.saturating_sub(tokens_out_est),
    };

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(usage_path(root))?;
    writeln!(file, "{}", serde_json::to_string(&event)?)?;
    registry::touch_default(root.as_str());
    Ok(())
}

fn usage_path(root: &Utf8Path) -> Utf8PathBuf {
    root.join(".repolens").join("usage.jsonl")
}

fn resolve_session(dir: &Utf8Path) -> (String, String) {
    if let Ok(value) = std::env::var("REPOLENS_SESSION")
        && !value.trim().is_empty()
    {
        return (value, "env".to_string());
    }

    let path = dir.join("session");
    if let Ok(value) = fs::read_to_string(&path) {
        let value = value.trim();
        if !value.is_empty() {
            return (value.to_string(), "repo".to_string());
        }
    }

    let id = generate_session_id();
    if fs::write(&path, &id).is_ok() {
        return (id, "repo".to_string());
    }

    (generate_session_id(), "ephemeral".to_string())
}

fn build_gain_report(records: &[UsageRecord]) -> GainReport {
    let mut by_tool = BTreeMap::new();
    let mut by_project = BTreeMap::new();
    let mut by_mode = BTreeMap::new();
    let mut by_level = BTreeMap::new();
    let mut by_parser = BTreeMap::new();
    let mut by_savings_source = BTreeMap::new();
    let mut by_baseline = BTreeMap::new();
    let mut total = GainBucket::default();

    for record in records {
        add_record(&mut total, record);
        add_record(by_tool.entry(tool_bucket(record)).or_default(), record);
        if !record.project.is_empty() {
            add_record(
                by_project.entry(record.project.clone()).or_default(),
                record,
            );
        }
        add_record(
            by_mode
                .entry(non_empty(&record.mode, "unknown"))
                .or_default(),
            record,
        );
        if let Some(level) = &record.level {
            add_record(
                by_level.entry(level_bucket(record, level)).or_default(),
                record,
            );
        }
        let parser = parser_bucket(record);
        add_record(by_parser.entry(parser).or_default(), record);
        add_record(
            by_savings_source
                .entry(savings_source_bucket(record))
                .or_default(),
            record,
        );
        add_record(
            by_baseline.entry(baseline_bucket(record)).or_default(),
            record,
        );
    }

    finalize_bucket(&mut total);
    for map in [
        &mut by_tool,
        &mut by_project,
        &mut by_mode,
        &mut by_level,
        &mut by_parser,
        &mut by_savings_source,
        &mut by_baseline,
    ] {
        for bucket in map.values_mut() {
            finalize_bucket(bucket);
        }
    }

    GainReport {
        period: "all".to_string(),
        generated_at: utc_now(),
        estimate_note: ESTIMATE_NOTE,
        events: records.len(),
        projects: Vec::new(),
        by_tool,
        by_project,
        by_mode,
        by_level,
        by_parser,
        by_savings_source,
        by_baseline,
        total,
    }
}

fn add_record(bucket: &mut GainBucket, record: &UsageRecord) {
    bucket.events += 1;
    bucket.bytes_raw += record.bytes_raw;
    bucket.bytes_out += record.bytes_out;
    bucket.tokens_raw_est += record.tokens_raw_est;
    bucket.tokens_out_est += record.tokens_out_est;
    bucket.tokens_saved_est += record.tokens_saved_est;
}

fn finalize_bucket(bucket: &mut GainBucket) {
    bucket.reduction_ratio = if bucket.tokens_raw_est == 0 {
        0.0
    } else {
        bucket.tokens_saved_est as f64 / bucket.tokens_raw_est as f64
    };
}

fn print_gain_text(report: &GainReport, all: bool) {
    let scope = if all { "all projects" } else { "this project" };
    let period = if report.period == "all" {
        "all time".to_string()
    } else {
        report.period.clone()
    };
    println!("RepoLens gain - {scope}, {period} (ESTIMATES)");
    println!("Events logged          : {}", report.events);
    println!(
        "Without RepoLens (est.): {} tokens",
        report.total.tokens_raw_est
    );
    println!(
        "With RepoLens (est.)   : {} tokens",
        report.total.tokens_out_est
    );
    println!("Tokens saved (est.)    : {}", report.total.tokens_saved_est);
    println!(
        "Reduction (est.)       : {:.1}%",
        report.total.reduction_ratio * 100.0
    );
    println!();
    println!("By tool (calls | without est. | with est. | saved est.):");
    for (tool, bucket) in &report.by_tool {
        println!(
            "  {tool:<10} {:>6} | {:>10} | {:>10} | {:>10} ({:.1}%)",
            bucket.events,
            bucket.tokens_raw_est,
            bucket.tokens_out_est,
            bucket.tokens_saved_est,
            bucket.reduction_ratio * 100.0
        );
    }
    if all && !report.by_project.is_empty() {
        println!();
        println!("By project (calls | saved est.):");
        for (project, bucket) in &report.by_project {
            println!(
                "  {project} : {} | {} ({:.1}%)",
                bucket.events,
                bucket.tokens_saved_est,
                bucket.reduction_ratio * 100.0
            );
        }
    }
    println!();
    println!("By mode:");
    for (mode, bucket) in &report.by_mode {
        println!(
            "  {mode} ({}) : {:.1}% reduction",
            bucket.events,
            bucket.reduction_ratio * 100.0
        );
    }
    println!();
    println!("By baseline:");
    for (baseline, bucket) in &report.by_baseline {
        println!(
            "  {baseline} ({}) : {:.1}% reduction",
            bucket.events,
            bucket.reduction_ratio * 100.0
        );
    }
    println!();
    println!("By level:");
    for (level, bucket) in &report.by_level {
        println!(
            "  {level} ({}) : {:.1}% reduction",
            bucket.events,
            bucket.reduction_ratio * 100.0
        );
    }
    println!();
    println!("By savings source:");
    for (source, bucket) in &report.by_savings_source {
        println!(
            "  {source} ({}) : {:.1}% reduction",
            bucket.events,
            bucket.reduction_ratio * 100.0
        );
    }
    println!();
    println!("By parser:");
    for (parser, bucket) in &report.by_parser {
        println!("  {parser} ({})", bucket.events);
    }
    println!();
    println!("Note: {ESTIMATE_NOTE}");
}

fn tool_bucket(record: &UsageRecord) -> String {
    let tool = record.cmd.strip_prefix("repolens_").unwrap_or(&record.cmd);
    non_empty(tool, "unknown")
}

fn baseline_bucket(record: &UsageRecord) -> String {
    match &record.baseline {
        Some(baseline) => baseline.clone(),
        // v1 events were all whole-file comparisons (read, smart).
        None => "full_file".to_string(),
    }
}

fn level_bucket(record: &UsageRecord, level: &str) -> String {
    if level != "normal" {
        return level.to_string();
    }

    match record.savings_source.as_deref() {
        Some("line_range") => "normal_line_range".to_string(),
        Some("byte_cap") => "normal_byte_cap".to_string(),
        Some("line_range_and_byte_cap") => "normal_line_range_and_byte_cap".to_string(),
        Some("full_read") => "normal_full_read".to_string(),
        Some(source) => format!("normal_{source}"),
        None => "normal_read".to_string(),
    }
}

fn parser_bucket(record: &UsageRecord) -> String {
    if let Some(parser) = &record.parser {
        return parser.clone();
    }

    if record.fallback.unwrap_or(false) {
        "fallback".to_string()
    } else {
        "not_applicable".to_string()
    }
}

fn savings_source_bucket(record: &UsageRecord) -> String {
    record
        .savings_source
        .clone()
        .unwrap_or_else(|| "unknown".to_string())
}

fn estimate_tokens(bytes: usize) -> usize {
    // Approximation: token values are estimates, not exact tokenizer counts.
    bytes / 4
}

fn non_empty(value: &str, fallback: &str) -> String {
    if value.trim().is_empty() {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

/// Parses durations such as `7d`, `24h`, `30m`, `2w` or `90s` into seconds.
pub fn parse_since(raw: &str) -> Result<u64> {
    let raw = raw.trim();
    let split = raw
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(raw.len());
    let (number, unit) = raw.split_at(split);
    let Ok(number) = number.parse::<u64>() else {
        bail!("invalid duration {raw:?}: expected e.g. 7d, 24h, 30m, 2w");
    };
    let multiplier = match unit.trim().to_ascii_lowercase().as_str() {
        "s" => 1,
        "m" | "min" => 60,
        "h" => 3_600,
        "" | "d" => 86_400,
        "w" => 7 * 86_400,
        _ => bail!("invalid duration {raw:?}: unit must be s, m, h, d or w"),
    };
    Ok(number.saturating_mul(multiplier))
}

fn generate_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("sess_{nanos:x}")
}

fn unix_now_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

pub fn utc_now() -> String {
    format_unix_utc(unix_now_i64())
}

pub fn format_unix_ms(milliseconds: u64) -> String {
    format_unix_utc((milliseconds / 1_000) as i64)
}

pub fn format_unix_utc(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Parses the `YYYY-MM-DDTHH:MM:SSZ` timestamps written by `format_unix_utc`.
fn parse_utc(raw: &str) -> Option<i64> {
    let raw = raw.strip_suffix('Z')?;
    let (date, time) = raw.split_once('T')?;
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let mut time = time.split(':').map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (time.next()??, time.next()??, time.next()??);
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::{
        UsageRecord, build_gain_report, civil_from_days, format_unix_utc, parse_since, parse_utc,
        read_usage_records,
    };

    fn record(cmd: &str, raw: usize, out: usize) -> UsageRecord {
        serde_json::from_value(serde_json::json!({
            "cmd": cmd, "mode": "mcp", "bytes_raw": raw, "bytes_out": out,
            "tokens_raw_est": raw / 4, "tokens_out_est": out / 4,
            "tokens_saved_est": (raw / 4).saturating_sub(out / 4),
        }))
        .unwrap()
    }

    #[test]
    fn formats_unix_epoch_as_utc() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn converts_known_day() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }

    #[test]
    fn parses_timestamps_back_to_unix_seconds() {
        for seconds in [0, 951_782_400, 1_765_631_205, 4_102_444_800] {
            assert_eq!(parse_utc(&format_unix_utc(seconds)), Some(seconds));
        }
        assert_eq!(parse_utc("not a date"), None);
        assert_eq!(parse_utc(""), None);
    }

    #[test]
    fn parses_since_durations() {
        assert_eq!(parse_since("7d").unwrap(), 7 * 86_400);
        assert_eq!(parse_since("24h").unwrap(), 86_400);
        assert_eq!(parse_since("30m").unwrap(), 1_800);
        assert_eq!(parse_since("2w").unwrap(), 14 * 86_400);
        assert_eq!(parse_since("3").unwrap(), 3 * 86_400);
        assert!(parse_since("d").is_err());
        assert!(parse_since("7y").is_err());
    }

    #[test]
    fn gain_report_groups_usage_records() {
        let records = vec![
            UsageRecord {
                ts: String::new(),
                cmd: "read".to_string(),
                mode: "cli".to_string(),
                level: Some("compact".to_string()),
                parser: Some("tree-sitter-rust".to_string()),
                fallback: Some(false),
                savings_source: Some("compact".to_string()),
                baseline: None,
                bytes_raw: 400,
                bytes_out: 100,
                tokens_raw_est: 100,
                tokens_out_est: 25,
                tokens_saved_est: 75,
                project: String::new(),
            },
            UsageRecord {
                ts: String::new(),
                cmd: "read".to_string(),
                mode: "cli".to_string(),
                level: Some("normal".to_string()),
                parser: None,
                fallback: Some(false),
                savings_source: Some("line_range".to_string()),
                baseline: None,
                bytes_raw: 800,
                bytes_out: 200,
                tokens_raw_est: 200,
                tokens_out_est: 50,
                tokens_saved_est: 150,
                project: String::new(),
            },
        ];

        let report = build_gain_report(&records);

        assert_eq!(report.events, 2);
        assert_eq!(report.total.tokens_saved_est, 225);
        assert_eq!(report.by_mode["cli"].events, 2);
        assert_eq!(report.by_level["compact"].tokens_saved_est, 75);
        assert_eq!(report.by_level["normal_line_range"].tokens_saved_est, 150);
        assert_eq!(report.by_parser["not_applicable"].events, 1);
        assert_eq!(report.by_savings_source["line_range"].events, 1);
        assert!((report.total.reduction_ratio - 0.75).abs() < f64::EPSILON);
    }

    #[test]
    fn gain_report_counts_every_tool_and_project() {
        let mut records = vec![
            record("read", 4_000, 400),
            record("repolens_search", 8_000, 800),
            record("outline", 4_000, 200),
            record("symbol", 2_000, 100),
            record("status", 120, 120),
        ];
        records[0].project = "A".into();
        records[1].project = "B".into();
        let report = build_gain_report(&records);
        assert_eq!(report.events, 5);
        for tool in ["read", "search", "outline", "symbol", "status"] {
            assert_eq!(report.by_tool[tool].events, 1, "{tool}");
        }
        assert_eq!(report.by_tool["status"].tokens_saved_est, 0);
        assert_eq!(report.by_project["A"].events, 1);
        assert_eq!(report.by_project["B"].events, 1);
        assert_eq!(report.by_baseline["full_file"].events, 5);
    }

    #[test]
    fn reads_v1_and_v2_lines_and_skips_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("usage.jsonl")).unwrap();
        std::fs::write(
            &path,
            concat!(
                r#"{"v":1,"ts":"2026-01-01T00:00:00Z","session":"s","session_source":"repo","cmd":"read","mode":"cli","bytes_raw":400,"bytes_out":100,"tokens_raw_est":100,"tokens_out_est":25,"tokens_saved_est":75}"#,
                "\nnot json\n\n",
                r#"{"v":2,"ts":"2026-12-01T00:00:00Z","cmd":"search","mode":"mcp","baseline":"grep_equivalent","bytes_raw":800,"bytes_out":80,"tokens_raw_est":200,"tokens_out_est":20,"tokens_saved_est":180}"#,
                "\n"
            ),
        )
        .unwrap();
        let mut records = Vec::new();
        read_usage_records(&path, "P", &mut records).unwrap();
        assert_eq!(records.len(), 2);
        let report = build_gain_report(&records);
        assert_eq!(report.by_tool["search"].tokens_saved_est, 180);
        assert_eq!(report.by_baseline["grep_equivalent"].events, 1);
        assert_eq!(report.by_baseline["full_file"].events, 1);
        assert_eq!(report.by_project["P"].events, 2);
    }
}
