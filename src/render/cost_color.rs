//! Perceptually uniform Oklab cost gradient with log-sigmoid severity scaling.

const HILL_STEEPNESS: f64 = 1.6;
const BUDGET_HILL_STEEPNESS: f64 = 2.8;
const BUDGET_MIDPOINT_FRACTION: f64 = 0.55;

const ITEM_MIDPOINT_USD: f64 = 12.0;
const DAILY_MIDPOINT_USD: f64 = 35.0;
const WEEKLY_MIDPOINT_USD: f64 = 175.0;
const MONTHLY_MIDPOINT_USD: f64 = 550.0;
const ALL_TIME_ABSOLUTE_MIDPOINT_USD: f64 = 450.0;

const STOP_LOW: (u8, u8, u8) = (72, 204, 138);
const STOP_MID: (u8, u8, u8) = (238, 186, 56);
const STOP_HIGH: (u8, u8, u8) = (238, 76, 76);

/// Time-horizon context used to normalize USD cost into color severity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CostScale {
    /// Single row, model breakdown, or individual session.
    Item,
    /// Daily total, optionally anchored to a daily USD budget.
    Daily { budget: Option<f64> },
    /// Weekly total, optionally anchored to a weekly USD budget.
    Weekly { budget: Option<f64> },
    /// Monthly total, optionally anchored to a monthly USD budget.
    Monthly { budget: Option<f64> },
    /// Cumulative all-time total combining pace over elapsed days and absolute spend.
    AllTime {
        elapsed_days: u32,
        daily_budget: Option<f64>,
    },
}

impl CostScale {
    /// Derive an unbudgeted scale from a report period label (`"daily"`, `"weekly"`, `"monthly"`).
    #[must_use]
    pub fn from_period(period: &str) -> Self {
        if period.eq_ignore_ascii_case("weekly") {
            Self::Weekly { budget: None }
        } else if period.eq_ignore_ascii_case("monthly") {
            Self::Monthly { budget: None }
        } else {
            Self::Daily { budget: None }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Oklab {
    l: f64,
    a: f64,
    b: f64,
}

#[must_use]
fn hill(x: f64, midpoint: f64, k: f64) -> f64 {
    if !x.is_finite() || x <= 0.0 || !midpoint.is_finite() || midpoint <= 0.0 {
        return 0.0;
    }
    let ratio = x / midpoint;
    (1.0 / (1.0 + ratio.powf(-k))).clamp(0.0, 1.0)
}

#[must_use]
fn hill_with_optional_budget(cost: f64, default_midpoint: f64, budget: Option<f64>) -> f64 {
    match budget {
        Some(limit) if limit.is_finite() && limit > 0.0 => hill(
            cost,
            limit * BUDGET_MIDPOINT_FRACTION,
            BUDGET_HILL_STEEPNESS,
        ),
        _ => hill(cost, default_midpoint, HILL_STEEPNESS),
    }
}

/// Map a USD cost value into normalized severity `[0.0, 1.0]` for `scale`.
///
/// Returns `None` for zero, negative, or non-finite values.
#[must_use]
pub fn cost_severity(cost: f64, scale: CostScale) -> Option<f64> {
    if !cost.is_finite() || cost <= 0.0 {
        return None;
    }
    let severity = match scale {
        CostScale::Item => hill(cost, ITEM_MIDPOINT_USD, HILL_STEEPNESS),
        CostScale::Daily { budget } => hill_with_optional_budget(cost, DAILY_MIDPOINT_USD, budget),
        CostScale::Weekly { budget } => {
            hill_with_optional_budget(cost, WEEKLY_MIDPOINT_USD, budget)
        }
        CostScale::Monthly { budget } => {
            hill_with_optional_budget(cost, MONTHLY_MIDPOINT_USD, budget)
        }
        CostScale::AllTime {
            elapsed_days,
            daily_budget,
        } => {
            let days = f64::from(elapsed_days.max(1));
            let avg_daily = cost / days;
            let t_pace = cost_severity(
                avg_daily,
                CostScale::Daily {
                    budget: daily_budget,
                },
            )
            .unwrap_or(0.0);
            let t_abs = hill(cost, ALL_TIME_ABSOLUTE_MIDPOINT_USD, HILL_STEEPNESS);
            t_pace.max(t_abs)
        }
    };
    Some(severity.clamp(0.0, 1.0))
}

#[must_use]
fn srgb_to_linear(channel: f64) -> f64 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

#[must_use]
fn linear_to_srgb(channel: f64) -> f64 {
    let clamped = channel.clamp(0.0, 1.0);
    if clamped <= 0.003_130_8 {
        12.92 * clamped
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    }
}

#[must_use]
fn rgb_to_oklab((r8, g8, b8): (u8, u8, u8)) -> Oklab {
    let red = srgb_to_linear(f64::from(r8) / 255.0);
    let green = srgb_to_linear(f64::from(g8) / 255.0);
    let blue = srgb_to_linear(f64::from(b8) / 255.0);

    let lms_l = (0.412_221_470_8 * red + 0.536_332_536_3 * green + 0.051_445_992_9 * blue).cbrt();
    let lms_m = (0.211_903_498_2 * red + 0.680_699_545_1 * green + 0.107_396_956_6 * blue).cbrt();
    let lms_s = (0.088_302_461_9 * red + 0.281_718_837_6 * green + 0.629_978_700_5 * blue).cbrt();

    Oklab {
        l: 0.210_454_255_3 * lms_l + 0.793_617_785_0 * lms_m - 0.004_072_046_8 * lms_s,
        a: 1.977_998_495_1 * lms_l - 2.428_592_205_0 * lms_m + 0.450_593_709_9 * lms_s,
        b: 0.025_904_037_1 * lms_l + 0.782_771_766_2 * lms_m - 0.808_675_766_0 * lms_s,
    }
}

#[must_use]
fn oklab_to_rgb(lab: Oklab) -> (u8, u8, u8) {
    let l_root = lab.l + 0.396_337_777_4 * lab.a + 0.215_803_757_3 * lab.b;
    let m_root = lab.l - 0.105_561_345_8 * lab.a - 0.063_854_172_8 * lab.b;
    let s_root = lab.l - 0.089_484_177_5 * lab.a - 1.291_485_548_0 * lab.b;

    let lms_l = l_root * l_root * l_root;
    let lms_m = m_root * m_root * m_root;
    let lms_s = s_root * s_root * s_root;

    let red = 4.076_741_662_1 * lms_l - 3.307_711_591_3 * lms_m + 0.230_969_929_2 * lms_s;
    let green = -1.268_438_004_6 * lms_l + 2.609_757_401_1 * lms_m - 0.341_319_396_5 * lms_s;
    let blue = -0.004_196_086_3 * lms_l - 0.703_418_614_7 * lms_m + 1.707_614_701_0 * lms_s;

    let to_u8 = |lin: f64| -> u8 { (linear_to_srgb(lin) * 255.0).round().clamp(0.0, 255.0) as u8 };
    (to_u8(red), to_u8(green), to_u8(blue))
}

#[must_use]
fn lerp_oklab(a: Oklab, b: Oklab, t: f64) -> Oklab {
    Oklab {
        l: a.l + (b.l - a.l) * t,
        a: a.a + (b.a - a.a) * t,
        b: a.b + (b.b - a.b) * t,
    }
}

#[must_use]
fn rgb_for_severity(t: f64) -> (u8, u8, u8) {
    let clamped = t.clamp(0.0, 1.0);
    let low = rgb_to_oklab(STOP_LOW);
    let mid = rgb_to_oklab(STOP_MID);
    let high = rgb_to_oklab(STOP_HIGH);

    let lab = if clamped <= 0.5 {
        lerp_oklab(low, mid, clamped * 2.0)
    } else {
        lerp_oklab(mid, high, (clamped - 0.5) * 2.0)
    };
    oklab_to_rgb(lab)
}

/// Map a USD cost value to a perceptually interpolated `(r, g, b)` foreground color.
///
/// Returns `None` for zero, negative, or non-finite values (which should use dim styling).
#[must_use]
pub fn cost_rgb(cost: f64, scale: CostScale) -> Option<(u8, u8, u8)> {
    cost_severity(cost, scale).map(rgb_for_severity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_rgb_close(actual: (u8, u8, u8), expected: (u8, u8, u8)) {
        assert!(
            actual.0.abs_diff(expected.0) <= 1
                && actual.1.abs_diff(expected.1) <= 1
                && actual.2.abs_diff(expected.2) <= 1,
            "expected {expected:?} within +-1, got {actual:?}"
        );
    }

    #[test]
    fn non_positive_and_non_finite_costs_return_none() {
        for scale in [
            CostScale::Item,
            CostScale::Daily { budget: None },
            CostScale::Weekly {
                budget: Some(100.0),
            },
            CostScale::Monthly { budget: None },
            CostScale::AllTime {
                elapsed_days: 30,
                daily_budget: None,
            },
        ] {
            assert_eq!(cost_severity(0.0, scale), None);
            assert_eq!(cost_severity(-5.0, scale), None);
            assert_eq!(cost_severity(f64::NAN, scale), None);
            assert_eq!(cost_severity(f64::INFINITY, scale), None);
            assert_eq!(cost_severity(f64::NEG_INFINITY, scale), None);
            assert_eq!(cost_rgb(0.0, scale), None);
        }
    }

    #[test]
    fn severity_increases_monotonically_for_every_scale() {
        let costs = [0.01, 0.5, 5.0, 12.0, 35.0, 175.0, 550.0, 2000.0];
        let scales = [
            CostScale::Item,
            CostScale::Daily { budget: None },
            CostScale::Weekly { budget: None },
            CostScale::Monthly { budget: None },
            CostScale::Daily {
                budget: Some(100.0),
            },
            CostScale::AllTime {
                elapsed_days: 120,
                daily_budget: None,
            },
        ];

        for scale in scales {
            let mut prev = 0.0;
            for cost in costs {
                let sev = cost_severity(cost, scale).expect("positive cost");
                assert!(
                    sev > prev,
                    "expected severity to increase for scale {scale:?} at {cost}: {prev} -> {sev}"
                );
                assert!((0.0..=1.0).contains(&sev));
                prev = sev;
            }
        }
    }

    #[test]
    fn same_cost_varies_across_scales() {
        let item = cost_severity(35.0, CostScale::Item).unwrap();
        let daily = cost_severity(35.0, CostScale::Daily { budget: None }).unwrap();
        let weekly = cost_severity(35.0, CostScale::Weekly { budget: None }).unwrap();
        let monthly = cost_severity(35.0, CostScale::Monthly { budget: None }).unwrap();

        assert!(item > daily);
        assert!((daily - 0.5).abs() < 1e-9);
        assert!(daily > weekly);
        assert!(weekly > monthly);
    }

    #[test]
    fn budget_anchors_daily_severity() {
        let scale = CostScale::Daily {
            budget: Some(100.0),
        };
        let low = cost_severity(25.0, scale).unwrap();
        let mid = cost_severity(55.0, scale).unwrap();
        let full = cost_severity(100.0, scale).unwrap();

        assert!(low < 0.2);
        assert!((mid - 0.5).abs() < 1e-9);
        assert!(full > 0.8);
    }

    #[test]
    fn all_time_combines_pace_and_absolute_anchors() {
        let low_long = cost_severity(
            50.0,
            CostScale::AllTime {
                elapsed_days: 180,
                daily_budget: None,
            },
        )
        .unwrap();
        assert!(low_long < 0.1, "expected < 0.1, got {low_long}");

        let mid_abs = cost_severity(
            700.0,
            CostScale::AllTime {
                elapsed_days: 365,
                daily_budget: None,
            },
        )
        .unwrap();
        assert!(mid_abs > 0.6, "expected > 0.6, got {mid_abs}");

        let high_abs = cost_severity(
            7000.0,
            CostScale::AllTime {
                elapsed_days: 365,
                daily_budget: None,
            },
        )
        .unwrap();
        assert!(high_abs > 0.95, "expected > 0.95, got {high_abs}");

        let high_pace = cost_severity(
            100.0,
            CostScale::AllTime {
                elapsed_days: 2,
                daily_budget: None,
            },
        )
        .unwrap();
        assert!(high_pace > 0.55, "expected > 0.55, got {high_pace}");
    }

    #[test]
    fn oklab_endpoints_and_midpoint_preserve_luminance() {
        assert_rgb_close(rgb_for_severity(0.0), STOP_LOW);
        assert_rgb_close(rgb_for_severity(0.5), STOP_MID);
        assert_rgb_close(rgb_for_severity(1.0), STOP_HIGH);

        // Interpolated quarter/three-quarter points stay bright and readable on dark backgrounds
        let quarter = rgb_for_severity(0.25);
        assert!(
            quarter.1 >= 180,
            "expected bright green channel: {quarter:?}"
        );
        let three_quarter = rgb_for_severity(0.75);
        assert!(
            three_quarter.0 >= 220,
            "expected bright red channel: {three_quarter:?}"
        );
    }
}
