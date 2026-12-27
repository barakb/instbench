//! Tables for the terminal, and JSON and CSV files, and the gates `compare`
//! fails on.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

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

/// When a change in one count per op fails `compare`, as FalkorDB's bench
/// gates: it grew more than `pct` % *and* by more than `floor`; or, for a
/// change too small for the floor, it grew more than `steep` times and by more
/// than `steep_floor`. Every bound is strict.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub pct: f64,
    #[serde(default)]
    pub floor: f64,
    #[serde(default)]
    pub steep: Option<f64>,
    #[serde(default)]
    pub steep_floor: f64,
}

impl Gate {
    /// A gate on growth alone.
    pub fn pct(pct: f64) -> Gate {
        Gate {
            pct,
            floor: 0.0,
            steep: None,
            steep_floor: 0.0,
        }
    }

    /// Whether going from `base` to `head` crosses the gate. From a base of
    /// zero, any growth past the floor does.
    pub fn crosses(&self, base: f64, head: f64) -> bool {
        let growth = head - base;
        let ratio = if base > 0.0 {
            head / base
        } else if head > 0.0 {
            f64::INFINITY
        } else {
            1.0
        };
        (ratio > 1.0 + self.pct / 100.0 && growth > self.floor)
            || self
                .steep
                .is_some_and(|s| ratio > s && growth > self.steep_floor)
    }
}

/// The gates `compare` applies: instructions, and with `--memory`
/// allocations and allocated bytes. Cycles and peak memory are shown, never
/// gated: they vary from run to run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gates {
    pub instructions: Gate,
    pub allocs: Gate,
    pub alloc_bytes: Gate,
}

impl Gates {
    fn get(&self, e: Event) -> Option<&Gate> {
        match e {
            Event::Instructions => Some(&self.instructions),
            Event::Allocs => Some(&self.allocs),
            Event::AllocBytes => Some(&self.alloc_bytes),
            Event::Cycles | Event::BranchMisses => None,
        }
    }
}

impl CompareRow {
    /// The change in an event's count per op, in %; `None` when either side
    /// lacks it or the base is zero.
    pub fn change_pct(&self, e: Event) -> Option<f64> {
        let (b, h) = (self.base.per_op.get(&e)?, self.head.per_op.get(&e)?);
        (*b != 0.0).then(|| (h / b - 1.0) * 100.0)
    }

    /// The gated counts that crossed their gate.
    pub fn crossed(&self, gates: &Gates) -> Vec<Event> {
        Event::ALL
            .into_iter()
            .filter(|&e| {
                let (Some(gate), Some(b), Some(h)) = (
                    gates.get(e),
                    self.base.per_op.get(&e),
                    self.head.per_op.get(&e),
                ) else {
                    return false;
                };
                gate.crosses(*b, *h)
            })
            .collect()
    }

    /// Whether any gated count crossed its gate.
    pub fn regressed(&self, gates: &Gates) -> bool {
        !self.crossed(gates).is_empty()
    }
}

fn num(v: Option<&f64>) -> String {
    match v {
        None => "—".to_string(),
        Some(v) if v.abs() >= 100.0 => format!("{v:.0}"),
        Some(v) => format!("{v:.2}"),
    }
}

fn kib(v: Option<u64>) -> String {
    match v {
        None => "—".to_string(),
        Some(k) if k >= 10 * 1024 => format!("{:.1} MiB", k as f64 / 1024.0),
        Some(k) => format!("{k} KiB"),
    }
}

fn has_memory<'a>(mut samples: impl Iterator<Item = &'a Sample>) -> bool {
    samples.any(|s| s.per_op.contains_key(&Event::Allocs))
}

/// The table `instbench run` prints.
pub fn run_table(rows: &[Row]) -> String {
    let memory = has_memory(rows.iter().map(|r| &r.sample));
    let mut head = vec![
        "benchmark",
        "instr/op",
        "cycles/op",
        "IPC",
        "br-miss/op",
        "spread",
    ];
    if memory {
        head.extend(["allocs/op", "alloc B/op", "max RSS"]);
    }
    let mut lines = vec![head.into_iter().map(String::from).collect::<Vec<_>>()];
    for r in rows {
        let p = &r.sample.per_op;
        let ipc = match (p.get(&Event::Instructions), p.get(&Event::Cycles)) {
            (Some(i), Some(c)) if *c > 0.0 => format!("{:.2}", i / c),
            _ => "—".to_string(),
        };
        let mut line = vec![
            format!("{}{}", r.name, if r.sample.multiplexed { " *" } else { "" }),
            num(p.get(&Event::Instructions)),
            num(p.get(&Event::Cycles)),
            ipc,
            num(p.get(&Event::BranchMisses)),
            format!("{:.2}%", r.sample.spread_pct),
        ];
        if memory {
            line.extend([
                num(p.get(&Event::Allocs)),
                num(p.get(&Event::AllocBytes)),
                kib(r.sample.max_rss_kib),
            ]);
        }
        lines.push(line);
    }
    let mut out = align(&lines);
    if rows.iter().any(|r| r.sample.multiplexed) {
        out.push_str("* a hardware counter was shared between events; that value is an estimate\n");
    }
    out
}

/// The table `instbench compare` prints, with a verdict column.
pub fn compare_table(rows: &[CompareRow], gates: &Gates) -> String {
    let memory = has_memory(rows.iter().flat_map(|r| [&r.base, &r.head]));
    let mut head = vec![
        "benchmark",
        "instr/op base → head",
        "Δ",
        "cycles/op base → head",
        "Δ",
    ];
    if memory {
        head.extend([
            "allocs/op base → head",
            "Δ",
            "alloc B/op base → head",
            "Δ",
            "max RSS base → head",
        ]);
    }
    head.push("verdict");
    let mut lines = vec![head.into_iter().map(String::from).collect::<Vec<_>>()];
    let pct = |c: Option<f64>| c.map_or("—".to_string(), |c| format!("{c:+.1}%"));
    let pair = |r: &CompareRow, e| {
        format!(
            "{} → {}",
            num(r.base.per_op.get(&e)),
            num(r.head.per_op.get(&e))
        )
    };
    let threshold = gates.instructions.pct;
    for r in rows {
        let crossed = r.crossed(gates);
        let ci = r.change_pct(Event::Instructions);
        let cc = r.change_pct(Event::Cycles);
        let verdict = if !crossed.is_empty() {
            let names: Vec<&str> = crossed.iter().map(|e| e.name()).collect();
            format!("REGRESSION ({})", names.join(", "))
        } else if ci.is_some_and(|c| c < -threshold) {
            "faster".to_string()
        } else if cc.is_some_and(|c| c > 3.0 * threshold.max(1.0)) {
            // Cycles are noisy: shown, never failed on.
            "cycles up?".to_string()
        } else {
            "same".to_string()
        };
        let mut line = vec![
            r.name.clone(),
            pair(r, Event::Instructions),
            pct(ci),
            pair(r, Event::Cycles),
            pct(cc),
        ];
        if memory {
            line.extend([
                pair(r, Event::Allocs),
                pct(r.change_pct(Event::Allocs)),
                pair(r, Event::AllocBytes),
                pct(r.change_pct(Event::AllocBytes)),
                format!("{} → {}", kib(r.base.max_rss_kib), kib(r.head.max_rss_kib)),
            ]);
        }
        line.push(verdict);
        lines.push(line);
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

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map_or(String::new(), |v| v.to_string())
}

/// CSV of `run` results: one line per benchmark.
pub fn run_csv(rows: &[Row]) -> String {
    let mut out = String::from(
        "benchmark,instructions_per_op,cycles_per_op,branch_misses_per_op,spread_pct,runs,allocs_per_op,alloc_bytes_per_op,max_rss_kib\n",
    );
    for r in rows {
        let v = |e| opt(r.sample.per_op.get(&e));
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{}",
            csv_field(&r.name),
            v(Event::Instructions),
            v(Event::Cycles),
            v(Event::BranchMisses),
            r.sample.spread_pct,
            r.sample.runs,
            v(Event::Allocs),
            v(Event::AllocBytes),
            opt(r.sample.max_rss_kib),
        );
    }
    out
}

/// CSV of `compare` results.
pub fn compare_csv(rows: &[CompareRow]) -> String {
    let events = [
        (Event::Instructions, "instructions"),
        (Event::Cycles, "cycles"),
        (Event::Allocs, "allocs"),
        (Event::AllocBytes, "alloc_bytes"),
    ];
    let mut out = String::from("benchmark");
    for (_, n) in events {
        let _ = write!(out, ",base_{n}_per_op,head_{n}_per_op,{n}_change_pct");
    }
    out.push_str(",base_max_rss_kib,head_max_rss_kib\n");
    for r in rows {
        out.push_str(&csv_field(&r.name));
        for (e, _) in events {
            let _ = write!(
                out,
                ",{},{},{}",
                opt(r.base.per_op.get(&e)),
                opt(r.head.per_op.get(&e)),
                opt(r.change_pct(e))
            );
        }
        let _ = writeln!(
            out,
            ",{},{}",
            opt(r.base.max_rss_kib),
            opt(r.head.max_rss_kib)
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
            max_rss_kib: None,
        }
    }

    fn with_memory(mut s: Sample, allocs: f64, bytes: f64) -> Sample {
        s.per_op.insert(Event::Allocs, allocs);
        s.per_op.insert(Event::AllocBytes, bytes);
        s.max_rss_kib = Some(2048);
        s
    }

    fn gates(pct: f64) -> Gates {
        Gates {
            instructions: Gate::pct(pct),
            allocs: Gate::pct(5.0),
            alloc_bytes: Gate {
                pct: 10.0,
                floor: 64.0,
                steep: Some(8.0),
                steep_floor: 8.0,
            },
        }
    }

    #[test]
    fn a_regression_is_more_instructions_than_the_threshold() {
        let row = |h| CompareRow {
            name: "x".into(),
            base: sample(100.0, 50.0),
            head: sample(h, 50.0),
        };
        assert!(row(103.5).regressed(&gates(3.0)));
        assert!(!row(102.9).regressed(&gates(3.0)));
        assert!(!row(90.0).regressed(&gates(3.0)));
        assert_eq!(
            row(110.0)
                .change_pct(Event::Instructions)
                .map(|c| c.round()),
            Some(10.0)
        );
    }

    #[test]
    fn a_gate_needs_the_growth_and_the_floor_or_the_steep_tier() {
        let g = Gate {
            pct: 10.0,
            floor: 64.0,
            steep: Some(8.0),
            steep_floor: 8.0,
        };
        assert!(g.crosses(1000.0, 1200.0), "+20%, +200 bytes");
        assert!(
            !g.crosses(100.0, 150.0),
            "+50% but only +50 bytes: under the floor"
        );
        assert!(g.crosses(4.0, 40.0), "10x, +36 bytes: the steep tier");
        assert!(
            !g.crosses(1.0, 9.0),
            "9x, but only +8 bytes: under the steep floor"
        );
        assert!(
            !g.crosses(1000.0, 1100.0),
            "exactly +10%: bounds are strict"
        );
        assert!(g.crosses(0.0, 100.0), "from nothing, past the floor");
        assert!(!g.crosses(0.0, 0.0));
    }

    #[test]
    fn the_verdict_names_each_count_that_crossed() {
        let row = CompareRow {
            name: "x".into(),
            base: with_memory(sample(100.0, 50.0), 10.0, 1000.0),
            head: with_memory(sample(101.0, 50.0), 12.0, 1500.0),
        };
        assert_eq!(row.crossed(&gates(3.0)), [Event::Allocs, Event::AllocBytes]);
        let t = compare_table(&[row], &gates(3.0));
        assert!(
            t.lines()
                .nth(2)
                .unwrap()
                .ends_with("REGRESSION (allocs, alloc-bytes)"),
            "{t}"
        );
        assert!(t.contains("max RSS base → head"), "{t}");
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
        let t = compare_table(&rows, &gates(3.0));
        let line = |n: &str| t.lines().find(|l| l.starts_with(n)).unwrap().to_string();
        assert!(line("slow").ends_with("REGRESSION (instructions)"), "{t}");
        assert!(line("fast").ends_with("faster"), "{t}");
        assert!(line("same").ends_with("same"), "{t}");
        assert!(
            !t.contains("allocs/op"),
            "no memory columns without --memory: {t}"
        );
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
