//! Tables for the terminal, and JSON and CSV files.

use std::fmt::Write as _;

use serde::Serialize;

use crate::counters::Event;
use crate::measure::Sample;

/// One benchmark's result.
#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub name: String,
    pub sample: Sample,
}

/// One benchmark measured in two trees.
#[derive(Clone, Debug, Serialize)]
pub struct CompareRow {
    pub name: String,
    pub base: Sample,
    pub head: Sample,
}

impl CompareRow {
    /// The change in an event's count per op, in %; `None` when either side
    /// lacks it or the base is zero.
    pub fn change_pct(&self, e: Event) -> Option<f64> {
        let (b, h) = (self.base.per_op.get(&e)?, self.head.per_op.get(&e)?);
        (*b != 0.0).then(|| (h / b - 1.0) * 100.0)
    }

    /// Whether instructions per op grew more than `threshold` %.
    pub fn regressed(&self, threshold: f64) -> bool {
        self.change_pct(Event::Instructions)
            .is_some_and(|c| c > threshold)
    }
}

fn num(v: Option<&f64>) -> String {
    match v {
        None => "—".to_string(),
        Some(v) if v.abs() >= 100.0 => format!("{v:.0}"),
        Some(v) => format!("{v:.2}"),
    }
}

/// The table `instbench run` prints.
pub fn run_table(rows: &[Row]) -> String {
    let mut lines = vec![vec![
        "benchmark".to_string(),
        "instr/op".to_string(),
        "cycles/op".to_string(),
        "IPC".to_string(),
        "br-miss/op".to_string(),
        "spread".to_string(),
    ]];
    for r in rows {
        let p = &r.sample.per_op;
        let ipc = match (p.get(&Event::Instructions), p.get(&Event::Cycles)) {
            (Some(i), Some(c)) if *c > 0.0 => format!("{:.2}", i / c),
            _ => "—".to_string(),
        };
        lines.push(vec![
            format!("{}{}", r.name, if r.sample.multiplexed { " *" } else { "" }),
            num(p.get(&Event::Instructions)),
            num(p.get(&Event::Cycles)),
            ipc,
            num(p.get(&Event::BranchMisses)),
            format!("{:.2}%", r.sample.spread_pct),
        ]);
    }
    let mut out = align(&lines);
    if rows.iter().any(|r| r.sample.multiplexed) {
        out.push_str("* a hardware counter was shared between events; that value is an estimate\n");
    }
    out
}

/// The table `instbench compare` prints, with a verdict column.
pub fn compare_table(rows: &[CompareRow], threshold: f64) -> String {
    let mut lines = vec![vec![
        "benchmark".to_string(),
        "instr/op base → head".to_string(),
        "Δ".to_string(),
        "cycles/op base → head".to_string(),
        "Δ".to_string(),
        "verdict".to_string(),
    ]];
    let pct = |c: Option<f64>| c.map_or("—".to_string(), |c| format!("{c:+.1}%"));
    for r in rows {
        let ci = r.change_pct(Event::Instructions);
        let cc = r.change_pct(Event::Cycles);
        let verdict = if r.regressed(threshold) {
            "REGRESSION".to_string()
        } else if ci.is_some_and(|c| c < -threshold) {
            "faster".to_string()
        } else if cc.is_some_and(|c| c > 3.0 * threshold.max(1.0)) {
            // Cycles are noisy: shown, never failed on.
            "cycles up?".to_string()
        } else {
            "same".to_string()
        };
        lines.push(vec![
            r.name.clone(),
            format!(
                "{} → {}",
                num(r.base.per_op.get(&Event::Instructions)),
                num(r.head.per_op.get(&Event::Instructions))
            ),
            pct(ci),
            format!(
                "{} → {}",
                num(r.base.per_op.get(&Event::Cycles)),
                num(r.head.per_op.get(&Event::Cycles))
            ),
            pct(cc),
            verdict,
        ]);
    }
    align(&lines)
}

fn align(lines: &[Vec<String>]) -> String {
    let cols = lines[0].len();
    let width: Vec<usize> = (0..cols)
        .map(|c| {
            lines
                .iter()
                .map(|l| l[c].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        for (c, cell) in l.iter().enumerate() {
            let pad = width[c] - cell.chars().count();
            if c == 0 {
                let _ = write!(out, "{cell}{}", " ".repeat(pad));
            } else {
                let _ = write!(out, "  {}{cell}", " ".repeat(pad));
            }
        }
        out.push('\n');
        if i == 0 {
            let total: usize = width.iter().sum::<usize>() + 2 * (cols - 1);
            out.push_str(&"─".repeat(total));
            out.push('\n');
        }
    }
    out
}

/// CSV of `run` results: one line per benchmark.
pub fn run_csv(rows: &[Row]) -> String {
    let mut out = String::from(
        "benchmark,instructions_per_op,cycles_per_op,branch_misses_per_op,spread_pct,runs\n",
    );
    for r in rows {
        let p = &r.sample.per_op;
        let v = |e| p.get(&e).map_or(String::new(), |v: &f64| v.to_string());
        let _ = writeln!(
            out,
            "{},{},{},{},{},{}",
            csv_field(&r.name),
            v(Event::Instructions),
            v(Event::Cycles),
            v(Event::BranchMisses),
            r.sample.spread_pct,
            r.sample.runs
        );
    }
    out
}

/// CSV of `compare` results.
pub fn compare_csv(rows: &[CompareRow]) -> String {
    let mut out = String::from(
        "benchmark,base_instructions_per_op,head_instructions_per_op,instructions_change_pct,base_cycles_per_op,head_cycles_per_op,cycles_change_pct\n",
    );
    let v = |s: &Sample, e| {
        s.per_op
            .get(&e)
            .map_or(String::new(), |v: &f64| v.to_string())
    };
    for r in rows {
        let c = |e| r.change_pct(e).map_or(String::new(), |c| c.to_string());
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{}",
            csv_field(&r.name),
            v(&r.base, Event::Instructions),
            v(&r.head, Event::Instructions),
            c(Event::Instructions),
            v(&r.base, Event::Cycles),
            v(&r.head, Event::Cycles),
            c(Event::Cycles)
        );
    }
    out
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(i: f64, c: f64) -> Sample {
        Sample {
            per_op: [(Event::Instructions, i), (Event::Cycles, c)].into(),
            spread_pct: 0.1,
            runs: 3,
            multiplexed: false,
        }
    }

    #[test]
    fn a_regression_is_more_instructions_than_the_threshold() {
        let row = |h| CompareRow {
            name: "x".into(),
            base: sample(100.0, 50.0),
            head: sample(h, 50.0),
        };
        assert!(row(103.5).regressed(3.0));
        assert!(!row(102.9).regressed(3.0));
        assert!(!row(90.0).regressed(3.0));
        assert_eq!(
            row(110.0)
                .change_pct(Event::Instructions)
                .map(|c| c.round()),
            Some(10.0)
        );
    }

    #[test]
    fn the_compare_table_names_the_verdict() {
        let rows = [
            CompareRow {
                name: "slow".into(),
                base: sample(100.0, 50.0),
                head: sample(120.0, 60.0),
            },
            CompareRow {
                name: "fast".into(),
                base: sample(100.0, 50.0),
                head: sample(80.0, 40.0),
            },
            CompareRow {
                name: "same".into(),
                base: sample(100.0, 50.0),
                head: sample(100.5, 51.0),
            },
        ];
        let t = compare_table(&rows, 3.0);
        let line = |n: &str| t.lines().find(|l| l.starts_with(n)).unwrap().to_string();
        assert!(line("slow").ends_with("REGRESSION"), "{t}");
        assert!(line("fast").ends_with("faster"), "{t}");
        assert!(line("same").ends_with("same"), "{t}");
    }

    #[test]
    fn csv_quotes_names_with_commas() {
        let rows = [Row {
            name: "a, b".into(),
            sample: sample(1.0, 2.0),
        }];
        let csv = run_csv(&rows);
        assert!(
            csv.lines().nth(1).unwrap().starts_with("\"a, b\",1,2,"),
            "{csv}"
        );
    }
}
