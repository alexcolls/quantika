//! A run's numbers, from its equity curve and trades.

use quantika_core::Ts;
use quantika_core::time::{DAY, YEAR};

/// What happened besides the equity curve, for [`metrics`].
pub struct Activity<'a> {
    /// Each closing fill's PnL, in the base currency.
    pub trades: &'a [f64],
    pub fees: f64,
    /// Value traded, in the base currency.
    pub traded: f64,
    /// The share of the curve's points with a position open.
    pub exposure: f64,
}

/// The run's numbers, by name, in the order to show them. Returns, volatility and the Sharpe
/// and Sortino ratios come from daily returns (the last point of each UTC day), annualized by
/// how many days a year the curve has, so stocks get ~252 and crypto 365. The risk-free rate is
/// taken as 0.
pub fn metrics(equity: &[(Ts, f64)], activity: &Activity) -> Vec<(&'static str, f64)> {
    let (Some(&(start, first)), Some(&(end, last))) = (equity.first(), equity.last()) else {
        return Vec::new();
    };
    let years = (end - start) as f64 / YEAR as f64;

    let mut daily: Vec<f64> = Vec::new();
    let mut day = start.div_euclid(DAY);
    for &(ts, value) in equity {
        match daily.last_mut() {
            Some(last) if ts.div_euclid(DAY) == day => *last = value,
            _ => daily.push(value),
        }
        day = ts.div_euclid(DAY);
    }
    let returns: Vec<f64> = (daily.windows(2))
        .filter(|pair| pair[0] != 0.0)
        .map(|pair| pair[1] / pair[0] - 1.0)
        .collect();
    let per_year = if years > 0.0 {
        returns.len() as f64 / years
    } else {
        0.0
    };
    let n = returns.len() as f64;
    let mean = returns.iter().sum::<f64>() / n.max(1.0);
    let var = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.0).max(1.0);
    let down = (returns.iter().map(|r| r.min(0.0).powi(2)).sum::<f64>() / n.max(1.0)).sqrt();
    let ratio = |over: f64| {
        if over > 0.0 {
            mean / over * per_year.sqrt()
        } else {
            0.0
        }
    };

    let (mut peak, mut peak_at, mut max_dd, mut longest) = (first, start, 0.0_f64, 0);
    // Whether the curve has been below `peak` since it was set: two highs in a row are no drawdown.
    let mut below = false;
    for &(ts, value) in equity {
        if value >= peak {
            if below {
                longest = longest.max(ts - peak_at);
            }
            (peak, peak_at, below) = (value, ts, false);
        } else {
            below = true;
            if peak > 0.0 {
                max_dd = max_dd.max(1.0 - value / peak);
            }
        }
    }
    if below {
        longest = longest.max(end - peak_at); // A drawdown still running.
    }

    let cagr = if years > 0.0 && first > 0.0 && last > 0.0 {
        (last / first).powf(1.0 / years) - 1.0
    } else {
        0.0
    };
    let trades = activity.trades;
    let won: f64 = trades.iter().filter(|&&pnl| pnl > 0.0).sum();
    let lost: f64 = -trades.iter().filter(|&&pnl| pnl < 0.0).sum::<f64>();
    let wins = trades.iter().filter(|&&pnl| pnl > 0.0).count();
    let average = equity.iter().map(|(_, value)| value).sum::<f64>() / equity.len() as f64;
    vec![
        (
            "total_return",
            if first != 0.0 {
                last / first - 1.0
            } else {
                0.0
            },
        ),
        ("cagr", cagr),
        ("volatility", var.sqrt() * per_year.sqrt()),
        ("sharpe", ratio(var.sqrt())),
        ("sortino", ratio(down)),
        ("max_drawdown", max_dd),
        ("max_drawdown_days", (longest / DAY) as f64),
        ("calmar", if max_dd > 0.0 { cagr / max_dd } else { 0.0 }),
        ("trades", trades.len() as f64),
        (
            "win_rate",
            if trades.is_empty() {
                0.0
            } else {
                wins as f64 / trades.len() as f64
            },
        ),
        // Undefined, not infinite, with no losing trade: NaN shows as —.
        (
            "profit_factor",
            if lost > 0.0 { won / lost } else { f64::NAN },
        ),
        ("exposure", activity.exposure),
        (
            "turnover",
            if years > 0.0 && average > 0.0 {
                activity.traded / average / years
            } else {
                0.0
            },
        ),
        ("fees", activity.fees),
        ("final_equity", last),
    ]
}

/// `value` as metric `name` reads best: `12.34%`, `1.52`, `231 d`, `4,210`.
pub fn format(name: &str, value: f64) -> String {
    if !value.is_finite() {
        return "—".to_owned();
    }
    match name {
        "total_return" | "cagr" | "volatility" | "max_drawdown" | "win_rate" | "exposure"
        | "known_to_model" => {
            format!("{:.2}%", value * 100.0)
        }
        "max_drawdown_days" => format!("{value:.0} d"),
        "trades" => format!("{value:.0}"),
        "turnover" => format!("{value:.2}×/y"),
        "fees" | "final_equity" => format!("{value:.2}"),
        _ => format!("{value:.2}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(metrics: &[(&str, f64)], name: &str) -> f64 {
        metrics.iter().find(|(n, _)| *n == name).expect(name).1
    }

    #[test]
    fn drawdown_return_and_trades_on_a_known_curve() {
        // A day apart: 100, 120, 90, 110, 130 over 4 days.
        let equity: Vec<(Ts, f64)> = [100.0, 120.0, 90.0, 110.0, 130.0]
            .iter()
            .enumerate()
            .map(|(day, &value)| (day as Ts * DAY, value))
            .collect();
        let activity = Activity {
            trades: &[10.0, -5.0, 15.0],
            fees: 2.0,
            traded: 0.0,
            exposure: 0.5,
        };
        let m = metrics(&equity, &activity);
        assert!((get(&m, "total_return") - 0.3).abs() < 1e-12);
        assert!(
            (get(&m, "max_drawdown") - 0.25).abs() < 1e-12,
            "120 down to 90"
        );
        assert_eq!(
            get(&m, "max_drawdown_days"),
            3.0,
            "from day 1 until day 4's new high"
        );
        assert_eq!(get(&m, "trades"), 3.0);
        assert!((get(&m, "win_rate") - 2.0 / 3.0).abs() < 1e-12);
        assert_eq!(get(&m, "profit_factor"), 5.0);
        assert_eq!(get(&m, "final_equity"), 130.0);
    }

    #[test]
    fn sharpe_of_daily_returns_annualizes_by_their_count() {
        // Alternating +1% and -0.5% daily for a year of 365 returns.
        let mut value = 100.0;
        let mut equity = vec![(0, value)];
        for day in 1..=365 {
            value *= if day % 2 == 1 { 1.01 } else { 0.995 };
            equity.push((day * DAY, value));
        }
        let m = metrics(
            &equity,
            &Activity {
                trades: &[],
                fees: 0.0,
                traded: 0.0,
                exposure: 1.0,
            },
        );
        let returns: Vec<f64> = (1..=365)
            .map(|d| if d % 2 == 1 { 0.01 } else { -0.005 })
            .collect();
        let mean = returns.iter().sum::<f64>() / 365.0;
        let sd = (returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / 364.0).sqrt();
        let per_year = 365.0 / (365.0 * DAY as f64 / YEAR as f64);
        assert!((get(&m, "sharpe") - mean / sd * per_year.sqrt()).abs() < 1e-9);
        assert!(get(&m, "profit_factor").is_nan());
        assert_eq!(format("profit_factor", f64::NAN), "—");
        assert_eq!(format("cagr", 0.1234), "12.34%");
    }

    #[test]
    fn several_points_a_day_count_as_one_return() {
        let equity = [(0, 100.0), (DAY / 2, 50.0), (DAY, 110.0), (DAY + 1, 121.0)];
        let m = metrics(
            &equity,
            &Activity {
                trades: &[],
                fees: 0.0,
                traded: 0.0,
                exposure: 0.0,
            },
        );
        assert!(
            (get(&m, "max_drawdown") - 0.5).abs() < 1e-12,
            "drawdowns see every point"
        );
        assert!((get(&m, "total_return") - 0.21).abs() < 1e-12);
    }

    fn idle() -> Activity<'static> {
        Activity {
            trades: &[],
            fees: 0.0,
            traded: 0.0,
            exposure: 0.0,
        }
    }

    #[test]
    fn an_empty_curve_has_no_metrics() {
        assert!(metrics(&[], &idle()).is_empty());
    }

    #[test]
    fn a_curve_that_only_rises_has_no_drawdown_and_no_sortino() {
        let equity: Vec<(Ts, f64)> = (0..=10)
            .map(|day| (day * DAY, 100.0 * 1.01_f64.powi(day as i32)))
            .collect();
        let m = metrics(&equity, &idle());
        assert_eq!(get(&m, "max_drawdown"), 0.0);
        assert_eq!(get(&m, "max_drawdown_days"), 0.0);
        assert_eq!(get(&m, "calmar"), 0.0, "no drawdown to divide by");
        assert_eq!(get(&m, "sortino"), 0.0, "no downside deviation");
        assert_eq!(get(&m, "win_rate"), 0.0, "no trades");
    }

    #[test]
    fn cagr_compounds_over_whole_years() {
        // 100 to 121 over two years is 10% a year.
        let equity = [(0, 100.0), (YEAR, 110.0), (2 * YEAR, 121.0)];
        let m = metrics(&equity, &idle());
        assert!((get(&m, "cagr") - 0.10).abs() < 1e-12);
    }

    #[test]
    fn format_reads_each_kind_of_metric() {
        assert_eq!(format("max_drawdown_days", 231.4), "231 d");
        assert_eq!(format("trades", 42.0), "42");
        assert_eq!(format("turnover", 3.456), "3.46×/y");
        assert_eq!(format("sharpe", 1.5234), "1.52");
        assert_eq!(format("win_rate", f64::INFINITY), "—");
    }

    #[test]
    fn a_drawdown_still_running_counts_until_the_end() {
        let equity = [(0, 100.0), (DAY, 120.0), (2 * DAY, 110.0), (5 * DAY, 115.0)];
        let m = metrics(&equity, &idle());
        assert_eq!(
            get(&m, "max_drawdown_days"),
            4.0,
            "from day 1's high to the last point"
        );
    }
}
