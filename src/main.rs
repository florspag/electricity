use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};

use electricity::dayahead::battery::BatterySpec;
use electricity::dayahead::data::{self, PriceSeries};
use electricity::dayahead::engine::{self, BacktestResult};
use electricity::dayahead::strategy::{DailySpread, DayAheadOptimal, RollingThreshold, Strategy};
use electricity::intraday::scenario::Scenario;
use electricity::intraday::session::{self, FailureConfig, SessionConfig};
use electricity::intraday::{Minute, replay};

#[derive(Parser)]
#[command(
    version,
    about = "Short-term power trading: day-ahead backtester and intraday trading robot"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Continuous intraday market with a wind-hedging robot.
    #[command(subcommand)]
    Intraday(IntradayCmd),
    /// Battery arbitrage on day-ahead auction prices.
    #[command(subcommand)]
    DayAhead(DayAheadCmd),
}

#[derive(Subcommand)]
enum IntradayCmd {
    /// Simulate one trading session and write the audit journal.
    Run(IntradayRunArgs),
    /// Rebuild positions and P&L from a journal and check them.
    Replay { journal: PathBuf },
}

#[derive(Args)]
struct IntradayRunArgs {
    #[arg(long, default_value_t = 7)]
    seed: u64,
    /// Wind farm capacity, MW.
    #[arg(long, default_value_t = 100.0)]
    capacity: f64,
    /// Imbalance penalty versus intraday fair value, EUR/MWh.
    #[arg(long, default_value_t = 25.0)]
    penalty: f64,
    #[arg(long, default_value = "out/journal.jsonl")]
    journal: PathBuf,
    /// Run without any injected failure.
    #[arg(long)]
    clean: bool,
    /// Exchange disconnection window on the delivery day, HH:MM-HH:MM.
    #[arg(long, default_value = "16:00-16:10")]
    disconnect: String,
    /// Probability that an order acknowledgement is lost.
    #[arg(long, default_value_t = 0.01)]
    lost_ack_prob: f64,
    /// Time (HH:MM) at which a buggy 10x-price order is generated.
    #[arg(long, default_value = "11:00")]
    fat_finger_at: String,
    /// Time (HH:MM) at which the manual kill switch is pressed.
    #[arg(long)]
    kill_at: Option<String>,
}

#[derive(Subcommand)]
enum DayAheadCmd {
    /// Generate a synthetic day-ahead price series as CSV.
    Generate {
        #[command(flatten)]
        source: SyntheticArgs,
        #[arg(short, long, default_value = "prices.csv")]
        out: PathBuf,
    },
    /// Run one or all battery strategies against a price series.
    Backtest {
        /// CSV with `timestamp,price` columns. Synthetic data is used if omitted.
        #[arg(short, long)]
        data: Option<PathBuf>,
        #[command(flatten)]
        source: SyntheticArgs,
        #[command(flatten)]
        battery: BatteryArgs,
        #[arg(short, long, value_enum, default_value = "all")]
        strategy: StrategyChoice,
        /// Directory to write per-strategy trade logs (CSV).
        #[arg(long)]
        export: Option<PathBuf>,
    },
}

#[derive(Args)]
struct SyntheticArgs {
    #[arg(long, default_value_t = 365)]
    days: u32,
    /// 60 for hourly, 15 for quarter-hourly products.
    #[arg(long, default_value_t = 60)]
    step_minutes: u32,
    #[arg(long, default_value_t = 42)]
    seed: u64,
}

#[derive(Args)]
struct BatteryArgs {
    /// Energy capacity, MWh.
    #[arg(long, default_value_t = 2.0)]
    capacity: f64,
    /// Power rating, MW.
    #[arg(long, default_value_t = 1.0)]
    power: f64,
    /// Round-trip efficiency.
    #[arg(long, default_value_t = 0.88)]
    efficiency: f64,
    /// Fees + degradation cost, EUR/MWh traded.
    #[arg(long, default_value_t = 0.5)]
    fee: f64,
}

#[derive(Clone, Copy, ValueEnum)]
enum StrategyChoice {
    Threshold,
    DailySpread,
    DaOptimal,
    All,
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Intraday(IntradayCmd::Run(args)) => run_intraday(args),
        Command::Intraday(IntradayCmd::Replay { journal }) => {
            let report = replay::replay(&journal)?;
            report.print();
            if !report.ok() {
                bail!("replay does not match the recorded P&L");
            }
            Ok(())
        }
        Command::DayAhead(cmd) => run_day_ahead(cmd),
    }
}

fn minute(hh_mm: &str) -> Result<Minute> {
    Scenario::minute_of(hh_mm).with_context(|| format!("expected HH:MM, got {hh_mm:?}"))
}

fn run_intraday(args: IntradayRunArgs) -> Result<()> {
    let mut cfg = SessionConfig::default();
    cfg.scenario.seed = args.seed;
    cfg.scenario.capacity_mw = args.capacity;
    cfg.scenario.imbalance_penalty = args.penalty;
    cfg.risk = electricity::intraday::robot::risk::RiskLimits::for_capacity(args.capacity);
    cfg.failures = if args.clean {
        FailureConfig::default()
    } else {
        let (down, up) = args
            .disconnect
            .split_once('-')
            .context("disconnect must be HH:MM-HH:MM")?;
        FailureConfig {
            disconnect: Some((minute(down)?, minute(up)?)),
            lost_ack_prob: args.lost_ack_prob,
            fat_finger_at: Some(minute(&args.fat_finger_at)?),
            kill_at: None,
        }
    };
    if let Some(t) = &args.kill_at {
        cfg.failures.kill_at = Some(minute(t)?);
    }

    let (report, journal) = session::run(&cfg);
    report.print();
    journal.write_jsonl(&args.journal)?;
    println!(
        "\njournal: {} events → {}",
        journal.records().len(),
        args.journal.display()
    );
    Ok(())
}

fn run_day_ahead(cmd: DayAheadCmd) -> Result<()> {
    match cmd {
        DayAheadCmd::Generate { source, out } => {
            let series = data::synthetic(source.days, source.step_minutes, source.seed);
            data::write_csv(&series, &out)?;
            println!("wrote {} periods to {}", series.len(), out.display());
        }
        DayAheadCmd::Backtest {
            data: path,
            source,
            battery,
            strategy,
            export,
        } => {
            let series = match path {
                Some(p) => data::load_csv(&p)?,
                None => data::synthetic(source.days, source.step_minutes, source.seed),
            };
            let spec = BatterySpec {
                capacity_mwh: battery.capacity,
                power_mw: battery.power,
                efficiency: battery.efficiency,
                fee_per_mwh: battery.fee,
            };
            spec.validate()?;

            let results: Vec<BacktestResult> = strategies(strategy)
                .iter_mut()
                .map(|s| engine::run(&series, spec, s.as_mut()))
                .collect();
            print_backtest(&series, &results);

            if let Some(dir) = export {
                std::fs::create_dir_all(&dir)?;
                for r in &results {
                    let name: String = r
                        .strategy
                        .chars()
                        .map(|c| {
                            if c.is_alphanumeric() || c == '-' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    let path = dir.join(format!("{name}.csv"));
                    r.write_csv(&path)?;
                    println!("trade log → {}", path.display());
                }
            }
        }
    }
    Ok(())
}

fn strategies(choice: StrategyChoice) -> Vec<Box<dyn Strategy>> {
    let threshold = || Box::new(RollingThreshold::default()) as Box<dyn Strategy>;
    let spread = || Box::new(DailySpread::new(0.0)) as Box<dyn Strategy>;
    let optimal = || Box::new(DayAheadOptimal::default()) as Box<dyn Strategy>;
    match choice {
        StrategyChoice::Threshold => vec![threshold()],
        StrategyChoice::DailySpread => vec![spread()],
        StrategyChoice::DaOptimal => vec![optimal()],
        StrategyChoice::All => vec![threshold(), spread(), optimal()],
    }
}

fn print_backtest(series: &PriceSeries, results: &[BacktestResult]) {
    let prices = series.prices();
    let mean = prices.iter().sum::<f64>() / prices.len() as f64;
    let negative = prices.iter().filter(|p| **p < 0.0).count();
    let first = series.points().first().unwrap().timestamp;
    let last = series.points().last().unwrap().timestamp;
    println!(
        "Data: {} → {} | {} periods of {} min | mean {:.2} EUR/MWh | {} negative",
        first.date(),
        last.date(),
        series.len(),
        (series.step_hours() * 60.0) as u32,
        mean,
        negative
    );
    let s = &results[0].spec;
    println!(
        "Battery: {} MWh / {} MW | η={:.0}% | fee {} EUR/MWh\n",
        s.capacity_mwh,
        s.power_mw,
        s.efficiency * 100.0,
        s.fee_per_mwh
    );

    let best = results
        .iter()
        .map(|r| r.metrics().total_pnl)
        .fold(f64::MIN, f64::max);
    println!(
        "{:<20} {:>12} {:>10} {:>8} {:>10} {:>8} {:>8} {:>8}",
        "strategy", "PnL (EUR)", "EUR/day", "Sharpe", "max DD", "win %", "cycles", "vs best"
    );
    println!("{}", "-".repeat(92));
    for r in results {
        let m = r.metrics();
        println!(
            "{:<20} {:>12.0} {:>10.1} {:>8.2} {:>10.0} {:>7.0}% {:>8.0} {:>7.0}%",
            r.strategy,
            m.total_pnl,
            m.avg_daily_pnl,
            m.sharpe,
            m.max_drawdown,
            m.profitable_days * 100.0,
            m.cycles,
            if best > 0.0 {
                m.total_pnl / best * 100.0
            } else {
                0.0
            }
        );
    }
}
