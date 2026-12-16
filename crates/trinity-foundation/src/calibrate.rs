//! Turn recorded step timings into step bounds, and check how well a bound
//! learned from earlier runs holds on a later run.
//!
//! Input is a benchmark sample file such as the Victory `all-samples.csv`
//! files: one row per sample, a run column, some grouping columns and a
//! timing column in nanoseconds. The last run is held out as the test set.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub label: &'static str,
    /// Quantile of the training samples; 1.0 means the maximum.
    pub quantile: f64,
    /// Multiplier applied on top.
    pub margin: f64,
}

pub const RULES: &[Rule] = &[
    Rule { label: "p95", quantile: 0.95, margin: 1.0 },
    Rule { label: "p99", quantile: 0.99, margin: 1.0 },
    Rule { label: "max", quantile: 1.0, margin: 1.0 },
    Rule { label: "max x1.25", quantile: 1.0, margin: 1.25 },
    Rule { label: "max x2", quantile: 1.0, margin: 2.0 },
];

#[derive(Debug, Clone, PartialEq)]
pub struct Coverage {
    pub rule: &'static str,
    pub test_samples: usize,
    pub exceeded: usize,
    /// Largest observed value divided by its bound, over all groups.
    pub worst_ratio: f64,
    /// Mean bound divided by mean training median: the price of safety.
    pub pessimism: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub groups: usize,
    pub train_samples: usize,
    pub held_out_run: String,
    pub coverage: Vec<Coverage>,
}

/// Split one line of simple CSV. Handles quoted fields with doubled quotes.
pub fn split_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.trim_end_matches(['\r', '\n']).chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => out.push(std::mem::take(&mut field)),
            _ => field.push(c),
        }
    }
    out.push(field);
    out
}

/// Nearest-rank quantile of an unsorted slice. `q = 1.0` is the maximum.
pub fn quantile(values: &mut [f64], q: f64) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let rank = ((q * values.len() as f64).ceil() as usize).clamp(1, values.len());
    values[rank - 1]
}

pub fn analyse(csv: &str, run_column: &str, group_columns: &[&str], value_column: &str) -> Result<Report, String> {
    let mut lines = csv.lines().filter(|l| !l.trim().is_empty());
    let header = split_line(lines.next().ok_or("empty file")?);
    let column = |name: &str| header.iter().position(|h| h == name).ok_or(format!("no column '{name}'"));
    let run_at = column(run_column)?;
    let value_at = column(value_column)?;
    let group_at = group_columns.iter().map(|g| column(g)).collect::<Result<Vec<_>, _>>()?;

    // group key -> run -> values
    let mut data: BTreeMap<Vec<String>, BTreeMap<String, Vec<f64>>> = BTreeMap::new();
    let mut runs: Vec<String> = Vec::new();
    for line in lines {
        let fields = split_line(line);
        let (Some(run), Some(value)) = (fields.get(run_at), fields.get(value_at).and_then(|v| v.parse::<f64>().ok())) else {
            continue;
        };
        let key = group_at.iter().map(|&i| fields.get(i).cloned().unwrap_or_default()).collect();
        if !runs.contains(run) {
            runs.push(run.clone());
        }
        data.entry(key).or_default().entry(run.clone()).or_default().push(value);
    }
    runs.sort_by(|a, b| a.parse::<f64>().unwrap_or(0.0).total_cmp(&b.parse::<f64>().unwrap_or(0.0)).then(a.cmp(b)));
    if runs.len() < 2 {
        return Err("need at least two runs to hold one out".into());
    }
    let held_out_run = runs.last().unwrap().clone();

    let mut coverage: Vec<Coverage> = RULES
        .iter()
        .map(|r| Coverage { rule: r.label, test_samples: 0, exceeded: 0, worst_ratio: 0.0, pessimism: 0.0 })
        .collect();
    let (mut groups, mut train_samples) = (0, 0);
    let mut bound_sum = vec![0.0; RULES.len()];
    let mut median_sum = 0.0;
    for by_run in data.values() {
        let mut train: Vec<f64> =
            by_run.iter().filter(|(run, _)| **run != held_out_run).flat_map(|(_, v)| v.iter().copied()).collect();
        let Some(test) = by_run.get(&held_out_run) else { continue };
        if train.is_empty() {
            continue;
        }
        groups += 1;
        train_samples += train.len();
        median_sum += quantile(&mut train, 0.5);
        for (i, rule) in RULES.iter().enumerate() {
            let bound = quantile(&mut train, rule.quantile) * rule.margin;
            bound_sum[i] += bound;
            let c = &mut coverage[i];
            c.test_samples += test.len();
            c.exceeded += test.iter().filter(|&&v| v > bound).count();
            if bound > 0.0 {
                c.worst_ratio = test.iter().fold(c.worst_ratio, |w, &v| w.max(v / bound));
            }
        }
    }
    if groups == 0 {
        return Err("no group has both training and held-out samples".into());
    }
    for (c, sum) in coverage.iter_mut().zip(bound_sum) {
        c.pessimism = if median_sum > 0.0 { sum / median_sum } else { 0.0 };
    }
    Ok(Report { groups, train_samples, held_out_run, coverage })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_splitting() {
        assert_eq!(split_line("\"a\",\"b,c\",3\r\n"), vec!["a", "b,c", "3"]);
        assert_eq!(split_line("x,\"say \"\"hi\"\"\","), vec!["x", "say \"hi\"", ""]);
    }

    #[test]
    fn nearest_rank_quantiles() {
        let mut v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(quantile(&mut v, 0.95), 95.0);
        assert_eq!(quantile(&mut v, 0.99), 99.0);
        assert_eq!(quantile(&mut v, 1.0), 100.0);
        assert_eq!(quantile(&mut [7.0], 0.5), 7.0);
    }

    #[test]
    fn held_out_run_is_scored_against_training_bounds() {
        let mut csv = String::from("\"run\",\"mode\",\"total_ns\"\n");
        for run in 1..=2 {
            for v in 1..=100 {
                csv += &format!("\"{run}\",\"A\",\"{v}\"\n");
            }
        }
        // Held-out run: 9 samples inside the training range, one far outside.
        for v in [10, 20, 30, 40, 50, 60, 70, 80, 97, 300] {
            csv += &format!("\"3\",\"A\",\"{v}\"\n");
        }
        let report = analyse(&csv, "run", &["mode"], "total_ns").unwrap();
        assert_eq!((report.groups, report.train_samples, report.held_out_run.as_str()), (1, 200, "3"));
        let by = |label: &str| report.coverage.iter().find(|c| c.rule == label).unwrap();
        assert_eq!((by("p95").test_samples, by("p95").exceeded), (10, 2));
        assert_eq!(by("p99").exceeded, 1);
        assert_eq!(by("max").exceeded, 1);
        assert_eq!(by("max x2").exceeded, 1);
        assert!((by("max").worst_ratio - 3.0).abs() < 1e-9);
    }

    #[test]
    fn reads_victory_recovery_timing_rows() {
        // The exact header written by victory-gpu's recovery_timing module.
        let mut csv = String::from("run,kind,size_class,sample,bytes,total_ns,pending,depth
");
        for run in 1..=3 {
            for sample in 0..40 {
                csv += &format!("{run},refresh,le64K,{sample},65536,{},0,0
", 1000 + sample * 10);
                csv += &format!("{run},submit_to_proven,le256M,{sample},67108864,{},1,2
", 3_000_000 + sample * 1000);
            }
        }
        let report = analyse(&csv, "run", &["kind", "size_class"], "total_ns").unwrap();
        assert_eq!((report.groups, report.train_samples, report.held_out_run.as_str()), (2, 160, "3"));
        assert!(report.coverage.iter().all(|c| c.test_samples == 80));
        assert_eq!(report.coverage.iter().find(|c| c.rule == "max").unwrap().exceeded, 0);
    }

    #[test]
    fn errors_are_reported() {
        assert!(analyse("", "run", &[], "v").is_err());
        assert!(analyse("run,v\n1,2\n", "run", &[], "missing").is_err());
        assert!(analyse("run,v\n1,2\n", "run", &[], "v").is_err());
    }
}
