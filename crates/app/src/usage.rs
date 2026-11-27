//! Lectura, filtrado y agregación local de usage (entrada/salida).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;

use roostly_core::Paths;
use termd::UsageRecord;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Today,
    Days7,
    Days30,
    All,
}

impl Period {
    pub fn cutoff(self, now: i64) -> Option<i64> {
        match self {
            Self::Today => Some(now - 86_400),
            Self::Days7 => Some(now - 7 * 86_400),
            Self::Days30 => Some(now - 30 * 86_400),
            Self::All => None,
        }
    }
}

pub fn load(paths: &Paths) -> Vec<UsageRecord> {
    let mut records = Vec::new();
    let path = paths.usage_dir().join("events.jsonl");
    let Ok(data) = std::fs::read_to_string(path) else {
        return records;
    };
    for line in data.lines() {
        if let Ok(record) = serde_json::from_str::<UsageRecord>(line) {
            records.push(record);
        }
    }
    records.sort_by_key(|record| record.timestamp);
    records
}

/// Elimina registros más antiguos que la retención configurada.
pub fn prune(paths: &Paths, months: u32, now: i64) -> std::io::Result<()> {
    let path = paths.usage_dir().join("events.jsonl");
    let Ok(data) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let cutoff = now - i64::from(months.max(1)) * 30 * 86_400;
    let mut kept = Vec::new();
    let mut removed = false;
    for line in data.lines() {
        match serde_json::from_str::<UsageRecord>(line) {
            Ok(record) if record.timestamp >= cutoff => kept.push(line),
            Ok(_) => removed = true,
            Err(_) => removed = true,
        }
    }
    if !removed {
        return Ok(());
    }
    let temp = path.with_extension("jsonl.tmp");
    let mut body = String::new();
    for line in kept {
        body.push_str(line);
        body.push('\n');
    }
    std::fs::write(&temp, body)?;
    std::fs::rename(temp, path)?;
    Ok(())
}

pub fn filtered(records: &[UsageRecord], period: Period, now: i64) -> Vec<&UsageRecord> {
    let cutoff = period.cutoff(now);
    records
        .iter()
        .filter(|record| cutoff.is_none_or(|cutoff| record.timestamp >= cutoff))
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct Totals {
    pub input: u64,
    pub output: u64,
    pub sessions: usize,
    pub turns: usize,
}

impl Totals {
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }
}

pub fn totals(records: &[&UsageRecord]) -> Totals {
    let mut sessions = BTreeSet::new();
    let mut totals = Totals::default();
    for record in records {
        totals.input = totals.input.saturating_add(record.input_tokens);
        totals.output = totals.output.saturating_add(record.output_tokens);
        sessions.insert(record.session);
        totals.turns += 1;
    }
    totals.sessions = sessions.len();
    totals
}

#[derive(Debug, Clone)]
pub struct Group {
    pub label: String,
    pub input: u64,
    pub output: u64,
    pub sessions: usize,
    pub turns: usize,
}

impl Group {
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }
}

pub fn by_label(records: &[&UsageRecord]) -> Vec<Group> {
    let mut map: BTreeMap<String, (u64, u64, BTreeSet<uuid::Uuid>, usize)> = BTreeMap::new();
    for record in records {
        let label = if record.label.trim().is_empty() {
            "—".to_owned()
        } else {
            record.label.clone()
        };
        let entry = map.entry(label).or_default();
        entry.0 = entry.0.saturating_add(record.input_tokens);
        entry.1 = entry.1.saturating_add(record.output_tokens);
        entry.2.insert(record.session);
        entry.3 += 1;
    }
    let mut groups: Vec<Group> = map
        .into_iter()
        .map(|(label, (input, output, sessions, turns))| Group {
            label,
            input,
            output,
            sessions: sessions.len(),
            turns,
        })
        .collect();
    groups.sort_by_key(|group| std::cmp::Reverse(group.total()));
    groups
}

pub fn by_session(records: &[&UsageRecord]) -> Vec<(String, Group)> {
    let mut map: BTreeMap<uuid::Uuid, (String, u64, u64, usize)> = BTreeMap::new();
    for record in records {
        let entry = map.entry(record.session).or_insert_with(|| {
            (
                if record.label.trim().is_empty() {
                    "—".to_owned()
                } else {
                    record.label.clone()
                },
                0,
                0,
                0,
            )
        });
        entry.1 = entry.1.saturating_add(record.input_tokens);
        entry.2 = entry.2.saturating_add(record.output_tokens);
        entry.3 += 1;
    }
    let mut groups: Vec<(String, Group)> = map
        .into_iter()
        .map(|(session, (label, input, output, turns))| {
            (
                session.to_string(),
                Group {
                    label,
                    input,
                    output,
                    sessions: 1,
                    turns,
                },
            )
        })
        .collect();
    groups.sort_by_key(|(_, group)| std::cmp::Reverse(group.total()));
    groups
}

pub fn export(paths: &Paths, records: &[&UsageRecord]) -> std::io::Result<PathBuf> {
    let dir = paths.usage_dir();
    std::fs::create_dir_all(&dir)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let path = dir.join(format!("export-{now}.csv"));
    let mut file = std::fs::File::create(&path)?;
    writeln!(
        file,
        "timestamp,session,label,input,output,total,model,source"
    )?;
    for record in records {
        writeln!(
            file,
            "{},{},{},{},{},{},{},{}",
            record.timestamp,
            record.session,
            csv(&record.label),
            record.input_tokens,
            record.output_tokens,
            record.input_tokens.saturating_add(record.output_tokens),
            csv(record.model.as_deref().unwrap_or("")),
            csv(&record.source)
        )?;
    }
    Ok(path)
}

fn csv(value: &str) -> String {
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

pub fn compact(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DayBucket {
    pub day: i64,
    pub input: u64,
    pub output: u64,
}

impl DayBucket {
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }
}

/// Serie diaria terminando hoy. Para "todo" se muestran los últimos 30 días.
pub fn daily(records: &[&UsageRecord], period: Period, now: i64) -> Vec<DayBucket> {
    let days = match period {
        Period::Today => 1,
        Period::Days7 => 7,
        Period::Days30 => 30,
        Period::All => 30,
    };
    let end = local_day_index(now);
    let start = end - days as i64 + 1;
    let mut buckets: Vec<DayBucket> = (start..=end)
        .map(|day| DayBucket {
            day,
            ..Default::default()
        })
        .collect();
    for record in records {
        let day = local_day_index(record.timestamp);
        if let Ok(index) = usize::try_from(day - start)
            && let Some(bucket) = buckets.get_mut(index)
        {
            bucket.input = bucket.input.saturating_add(record.input_tokens);
            bucket.output = bucket.output.saturating_add(record.output_tokens);
        }
    }
    buckets
}

/// Etiqueta "MM/DD" sin dependencias de zona horaria.
pub fn day_label(day: i64) -> String {
    let (_, month, date) = civil_from_days(day);
    format!("{month:02}/{date:02}")
}

#[derive(Debug, Clone)]
pub struct Heatmap {
    /// Filas de lunes a domingo, columnas de 0 a 23 h (hora local).
    pub cells: [[u64; 24]; 7],
    pub max: u64,
    pub peak: Option<(usize, usize)>,
}

/// Actividad agregada por día de la semana y hora local.
pub fn weekly(records: &[&UsageRecord]) -> Heatmap {
    let mut cells = [[0_u64; 24]; 7];
    for record in records {
        let (day, hour) = local_weekday_hour(record.timestamp);
        let total = record.input_tokens.saturating_add(record.output_tokens);
        cells[day][hour] = cells[day][hour].saturating_add(total);
    }
    let mut max = 0;
    let mut peak = None;
    for (day, row) in cells.iter().enumerate() {
        for (hour, value) in row.iter().enumerate() {
            if *value > max {
                max = *value;
                peak = Some((day, hour));
            }
        }
    }
    Heatmap { cells, max, peak }
}

/// Índice de día local (días desde 1970-01-01 en la zona horaria local).
fn local_day_index(timestamp: i64) -> i64 {
    // SAFETY: `localtime_r` escribe en un `tm` local y no guarda punteros.
    unsafe {
        let time = timestamp as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&time, &mut tm).is_null() {
            return days_from_civil(
                (tm.tm_year + 1900) as i64,
                (tm.tm_mon + 1) as u32,
                tm.tm_mday as u32,
            );
        }
    }
    timestamp.div_euclid(86_400)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month as i64;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn local_weekday_hour(timestamp: i64) -> (usize, usize) {
    // SAFETY: `localtime_r` escribe en un `tm` local y no guarda punteros.
    unsafe {
        let time = timestamp as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&time, &mut tm).is_null() {
            let day = ((tm.tm_wday + 6).rem_euclid(7)) as usize;
            let hour = (tm.tm_hour.clamp(0, 23)) as usize;
            return (day, hour);
        }
    }
    let days = timestamp.div_euclid(86_400);
    let day = (days + 3).rem_euclid(7) as usize;
    let hour = (timestamp.rem_euclid(86_400) / 3_600) as usize;
    (day, hour)
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn record(id: u128, ts: i64, label: &str, input: u64, output: u64) -> UsageRecord {
        UsageRecord {
            id: Uuid::from_u128(id),
            timestamp: ts,
            session: Uuid::from_u128(id + 100),
            label: label.into(),
            input_tokens: input,
            output_tokens: output,
            model: Some("test".into()),
            source: "test".into(),
        }
    }

    #[test]
    fn totals_and_groups() {
        let records = [
            record(1, 100, "api", 10, 5),
            record(2, 200, "api", 20, 10),
            record(3, 300, "web", 5, 1),
        ];
        let refs: Vec<_> = records.iter().collect();
        let totals = totals(&refs);
        assert_eq!((totals.input, totals.output, totals.turns), (35, 16, 3));
        assert_eq!(totals.sessions, 3);
        let groups = by_label(&refs);
        assert_eq!(groups[0].label, "api");
        assert_eq!(groups[0].total(), 45);
        assert_eq!(groups[0].turns, 2);
    }

    #[test]
    fn period_filter() {
        let records = vec![record(1, 100, "api", 1, 1), record(2, 1000, "api", 2, 2)];
        let refs = filtered(&records, Period::Today, 1000 + 86_400);
        assert_eq!(refs.len(), 1);
    }

    #[test]
    fn prune_removes_old_and_corrupt_records() {
        let dir = std::env::temp_dir().join(format!("roostly-usage-{}", uuid::Uuid::new_v4()));
        let paths = Paths::new(dir.join("state"), dir.join("run"));
        paths.ensure().unwrap();
        std::fs::create_dir_all(paths.usage_dir()).unwrap();
        let now = 2_000_000_000;
        let old = record(1, now - 400 * 86_400, "old", 1, 1);
        let new = record(2, now - 86_400, "new", 2, 2);
        let mut body = serde_json::to_string(&old).unwrap();
        body.push('\n');
        body.push_str(&serde_json::to_string(&new).unwrap());
        body.push_str("\nnot-json\n");
        std::fs::write(paths.usage_dir().join("events.jsonl"), body).unwrap();

        prune(&paths, 12, now).unwrap();
        let loaded = load(&paths);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].label, "new");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn csv_escapes() {
        assert_eq!(csv("a,b"), "\"a,b\"");
        assert_eq!(csv("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn daily_buckets_and_labels() {
        let now = 19_723 * 86_400 + 5_000;
        let records = [
            record(1, now - 100, "api", 3, 2),
            record(2, now - 86_400, "api", 1, 1),
        ];
        let refs: Vec<_> = records.iter().collect();
        let buckets = daily(&refs, Period::Days7, now);
        assert_eq!(buckets.len(), 7);
        assert_eq!(buckets.last().unwrap().total(), 5);
        assert_eq!(buckets[5].total(), 2);
        assert_eq!(day_label(19_723), "01/01");
    }

    #[test]
    fn weekly_accumulates_tokens() {
        let records = [record(1, 100, "api", 10, 5), record(2, 3_700, "api", 1, 2)];
        let refs: Vec<_> = records.iter().collect();
        let heat = weekly(&refs);
        assert_eq!(heat.cells.iter().flatten().sum::<u64>(), 18);
        assert_eq!(heat.max, 15);
        assert!(heat.peak.is_some());
    }
}
