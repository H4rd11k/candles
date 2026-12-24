use std::collections::VecDeque;

use crate::types::{
    sanitize_finite, DerivativesMetrics, DerivativesTick, LiqCluster, PositioningQuadrant,
};

#[derive(Debug, Clone)]
pub struct DerivativesEngine {
    latest: DerivativesTick,
    funding_interval_hours: u8,
    funding_history: VecDeque<f64>,
    oi_history: VecDeque<f64>,
    price_history: VecDeque<f64>,
}

impl Default for DerivativesEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl DerivativesEngine {
    pub fn new() -> Self {
        Self {
            latest: DerivativesTick {
                mark_price: 0.0,
                index_price: 0.0,
                funding_rate: 0.0,
                open_interest: 0.0,
                timestamp_ms: 0,
            },
            funding_interval_hours: 8,
            funding_history: VecDeque::with_capacity(120),
            oi_history: VecDeque::with_capacity(120),
            price_history: VecDeque::with_capacity(120),
        }
    }

    pub fn set_funding_interval_hours(&mut self, hours: u8) {
        self.funding_interval_hours = hours.clamp(1, 24);
    }

    pub fn reset(&mut self) {
        self.latest = DerivativesTick {
            mark_price: 0.0,
            index_price: 0.0,
            funding_rate: 0.0,
            open_interest: 0.0,
            timestamp_ms: 0,
        };
        self.funding_history.clear();
        self.oi_history.clear();
        self.price_history.clear();
    }

    pub fn latest_open_interest(&self) -> f64 {
        sanitize_finite(self.latest.open_interest, 0.0).max(0.0)
    }

    pub fn on_tick(&mut self, tick: DerivativesTick) {
        if !tick.mark_price.is_finite()
            || tick.mark_price <= 0.0
            || !tick.index_price.is_finite()
            || tick.index_price < 0.0
            || !tick.funding_rate.is_finite()
            || !tick.open_interest.is_finite()
            || tick.open_interest < 0.0
        {
            return;
        }
        self.latest = tick;
        self.funding_history.push_back(tick.funding_rate);
        self.oi_history.push_back(tick.open_interest);
        self.price_history.push_back(tick.mark_price);
        while self.funding_history.len() > 120 {
            self.funding_history.pop_front();
        }
        while self.oi_history.len() > 120 {
            self.oi_history.pop_front();
        }
        while self.price_history.len() > 120 {
            self.price_history.pop_front();
        }
    }

    pub fn metrics(&self, cvd_1m: f64) -> DerivativesMetrics {
        let mark = self.latest.mark_price;
        let index = if self.latest.index_price.is_finite() && self.latest.index_price > 0.0 {
            self.latest.index_price
        } else {
            mark
        };
        // True signed spot-perp basis in bps (can be positive in contango or negative in backwardation)
        let basis_bps = if index > 0.0 {
            ((mark - index) / index) * 10_000.0
        } else {
            0.0
        };
        // Venue-accurate annualized funding yield (supports 8h, 4h, or 1h altcoin funding intervals)
        let settlements_per_day = 24.0 / (self.funding_interval_hours.max(1) as f64);
        let annualized_funding_pct = self.latest.funding_rate * settlements_per_day * 365.0 * 100.0;
        // Implied annualized carry from instantaneous spot-perp basis over convergence cycle
        let annualized_basis_pct = if index > 0.0 {
            ((mark - index) / index) * settlements_per_day * 365.0 * 100.0
        } else {
            0.0
        };

        let funding_rate_pct = self.latest.funding_rate * 100.0;
        let funding_z_score = if self.funding_history.len() >= 10 {
            let n = self.funding_history.len() as f64;
            let mean = self.funding_history.iter().sum::<f64>() / n;
            let var = self
                .funding_history
                .iter()
                .map(|&f| (f - mean).powi(2))
                .sum::<f64>()
                / n;
            let std = var.sqrt().max(1e-6);
            ((self.latest.funding_rate - mean) / std).clamp(-5.0, 5.0)
        } else {
            0.0
        };

        let oi_change_pct = if let (Some(&first), Some(&last)) =
            (self.oi_history.front(), self.oi_history.back())
        {
            if first > 0.0 {
                ((last - first) / first) * 100.0
            } else {
                0.0
            }
        } else {
            0.0
        };

        let price_change_pct = if let (Some(&first), Some(&last)) =
            (self.price_history.front(), self.price_history.back())
        {
            if first > 0.0 {
                ((last - first) / first) * 100.0
            } else {
                0.0
            }
        } else {
            0.0
        };

        let quadrant = if price_change_pct > 0.03 && oi_change_pct > 0.05 && cvd_1m >= 0.0 {
            PositioningQuadrant::LongBuildUp
        } else if price_change_pct < -0.03 && oi_change_pct > 0.05 && cvd_1m <= 0.0 {
            PositioningQuadrant::ShortBuildUp
        } else if price_change_pct > 0.03 && oi_change_pct < -0.05 {
            PositioningQuadrant::ShortSqueeze
        } else if price_change_pct < -0.03 && oi_change_pct < -0.05 {
            PositioningQuadrant::LongLiquidation
        } else {
            PositioningQuadrant::NeutralRotation
        };

        let mut liq_clusters = Vec::with_capacity(8);
        if mark > 0.0 {
            for &(lev, weight) in &[(100u32, 0.22), (50, 0.35), (25, 0.28), (10, 0.15)] {
                let dist = 0.90 / (lev as f64);
                liq_clusters.push(LiqCluster {
                    price: mark * (1.0 + dist),
                    side: "short".to_string(),
                    intensity: weight,
                    leverage: lev,
                });
                liq_clusters.push(LiqCluster {
                    price: mark * (1.0 - dist),
                    side: "long".to_string(),
                    intensity: weight,
                    leverage: lev,
                });
            }
        }

        DerivativesMetrics {
            mark_price: sanitize_finite(mark, 0.0),
            index_price: sanitize_finite(index, 0.0),
            basis_bps: sanitize_finite(basis_bps, 0.0),
            annualized_funding_pct: sanitize_finite(annualized_funding_pct, 0.0),
            annualized_basis_pct: sanitize_finite(annualized_basis_pct, 0.0),
            funding_rate_pct: sanitize_finite(funding_rate_pct, 0.0),
            funding_z_score: sanitize_finite(funding_z_score, 0.0),
            open_interest: sanitize_finite(self.latest.open_interest, 0.0),
            oi_change_pct: sanitize_finite(oi_change_pct, 0.0),
            quadrant,
            liq_clusters,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_signed_basis_positive_and_negative() {
        let mut eng = DerivativesEngine::new();
        eng.on_tick(DerivativesTick {
            mark_price: 50_050.0,
            index_price: 50_000.0,
            funding_rate: 0.0001,
            open_interest: 100_000.0,
            timestamp_ms: 1000,
        });
        let m_pos = eng.metrics(1.0);
        assert!(
            (m_pos.basis_bps - 10.0).abs() < 1e-6,
            "Expected +10 bps positive basis, got {}",
            m_pos.basis_bps
        );
        assert!((m_pos.annualized_funding_pct - 10.95).abs() < 1e-6);

        eng.on_tick(DerivativesTick {
            mark_price: 49_950.0,
            index_price: 50_000.0,
            funding_rate: -0.0002,
            open_interest: 99_000.0,
            timestamp_ms: 2000,
        });
        let m_neg = eng.metrics(-1.0);
        assert!(
            (m_neg.basis_bps + 10.0).abs() < 1e-6,
            "Expected -10 bps negative basis, got {}",
            m_neg.basis_bps
        );
        // annualized_basis_pct must reflect actual basis, not copy funding
        assert!(
            (m_pos.annualized_basis_pct - m_pos.annualized_funding_pct).abs() > 1.0,
            "annualized_basis_pct should differ from annualized_funding_pct"
        );
        assert!((m_pos.annualized_basis_pct - 109.5).abs() < 1e-6);

        // NaN/Inf/negative ticks must be rejected
        eng.on_tick(DerivativesTick {
            mark_price: 50_000.0,
            index_price: f64::NAN,
            funding_rate: 0.0001,
            open_interest: 100_000.0,
            timestamp_ms: 3000,
        });
        assert!((eng.metrics(0.0).mark_price - 49_950.0).abs() < 1e-6);

        // reset() must clear self.latest too
        eng.reset();
        let m_rst = eng.metrics(0.0);
        assert_eq!(m_rst.mark_price, 0.0);
        assert_eq!(m_rst.open_interest, 0.0);
    }
}
