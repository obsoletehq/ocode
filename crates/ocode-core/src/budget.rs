use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::message::Usage;

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Pricing {
    pub input_per_1m_usd: f64,
    pub output_per_1m_usd: f64,
    #[serde(default)]
    pub cache_read_per_1m_usd: Option<f64>,
    /// Defaults to 1.25 times the input price.
    #[serde(default)]
    pub cache_write_per_1m_usd: Option<f64>,
}

impl Pricing {
    pub fn cost_usd(&self, usage: &Usage) -> f64 {
        let cache_price = self
            .cache_read_per_1m_usd
            .unwrap_or(self.input_per_1m_usd * 0.1);
        let write_price = self
            .cache_write_per_1m_usd
            .unwrap_or(self.input_per_1m_usd * 1.25);
        let micro_usd = usage.input_tokens as f64 * self.input_per_1m_usd
            + usage.output_tokens as f64 * self.output_per_1m_usd
            + usage.cache_read_tokens as f64 * cache_price
            + usage.cache_creation_tokens as f64 * write_price;
        micro_usd / 1_000_000.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BudgetLimits {
    pub max_tokens: u64,
    pub max_cost_usd: f64,
    pub warn_at_ratio: f64,
}

impl Default for BudgetLimits {
    fn default() -> Self {
        Self {
            max_tokens: 250_000,
            max_cost_usd: 5.0,
            warn_at_ratio: 0.8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetStatus {
    Ok,
    Warning,
    Exceeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct BudgetSnapshot {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    pub estimated_cost_usd: f64,
    pub max_tokens: u64,
    pub max_cost_usd: f64,
}

impl BudgetSnapshot {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_read_tokens + self.cache_creation_tokens
    }
}

pub struct BudgetTracker {
    max_tokens: AtomicU64,
    max_cost_micro_usd: AtomicU64,
    warn_at_ratio_bits: AtomicU64,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    cache_read_tokens: AtomicU64,
    cache_creation_tokens: AtomicU64,
    cost_micro_usd: AtomicU64,
}

impl BudgetTracker {
    pub fn new(limits: BudgetLimits) -> Self {
        Self {
            max_tokens: AtomicU64::new(limits.max_tokens),
            max_cost_micro_usd: AtomicU64::new(usd_to_micro(limits.max_cost_usd)),
            warn_at_ratio_bits: AtomicU64::new(limits.warn_at_ratio.to_bits()),
            input_tokens: AtomicU64::new(0),
            output_tokens: AtomicU64::new(0),
            cache_read_tokens: AtomicU64::new(0),
            cache_creation_tokens: AtomicU64::new(0),
            cost_micro_usd: AtomicU64::new(0),
        }
    }

    pub fn record(&self, usage: &Usage, pricing: &Pricing) -> BudgetStatus {
        self.input_tokens
            .fetch_add(usage.input_tokens, Ordering::SeqCst);
        self.output_tokens
            .fetch_add(usage.output_tokens, Ordering::SeqCst);
        self.cache_read_tokens
            .fetch_add(usage.cache_read_tokens, Ordering::SeqCst);
        self.cache_creation_tokens
            .fetch_add(usage.cache_creation_tokens, Ordering::SeqCst);
        self.cost_micro_usd
            .fetch_add(usd_to_micro(pricing.cost_usd(usage)), Ordering::SeqCst);
        self.status()
    }

    pub fn status(&self) -> BudgetStatus {
        let snapshot = self.snapshot();
        let token_ratio = if snapshot.max_tokens == 0 {
            0.0
        } else {
            snapshot.total_tokens() as f64 / snapshot.max_tokens as f64
        };
        let cost_ratio = if snapshot.max_cost_usd <= 0.0 {
            0.0
        } else {
            snapshot.estimated_cost_usd / snapshot.max_cost_usd
        };
        let ratio = token_ratio.max(cost_ratio);
        if ratio >= 1.0 {
            BudgetStatus::Exceeded
        } else if ratio >= f64::from_bits(self.warn_at_ratio_bits.load(Ordering::SeqCst)) {
            BudgetStatus::Warning
        } else {
            BudgetStatus::Ok
        }
    }

    pub fn snapshot(&self) -> BudgetSnapshot {
        BudgetSnapshot {
            input_tokens: self.input_tokens.load(Ordering::SeqCst),
            output_tokens: self.output_tokens.load(Ordering::SeqCst),
            cache_read_tokens: self.cache_read_tokens.load(Ordering::SeqCst),
            cache_creation_tokens: self.cache_creation_tokens.load(Ordering::SeqCst),
            estimated_cost_usd: self.cost_micro_usd.load(Ordering::SeqCst) as f64 / 1_000_000.0,
            max_tokens: self.max_tokens.load(Ordering::SeqCst),
            max_cost_usd: self.max_cost_micro_usd.load(Ordering::SeqCst) as f64 / 1_000_000.0,
        }
    }

    pub fn extend_limits(&self, extra_tokens: u64, extra_cost_usd: f64) {
        self.max_tokens.fetch_add(extra_tokens, Ordering::SeqCst);
        self.max_cost_micro_usd
            .fetch_add(usd_to_micro(extra_cost_usd), Ordering::SeqCst);
    }
}

fn usd_to_micro(usd: f64) -> u64 {
    (usd * 1_000_000.0).round().max(0.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, output: u64) -> Usage {
        Usage {
            input_tokens: input,
            output_tokens: output,
            ..Usage::default()
        }
    }

    #[test]
    fn pricing_converts_tokens_to_usd() {
        let pricing = Pricing {
            input_per_1m_usd: 3.0,
            output_per_1m_usd: 15.0,
            cache_read_per_1m_usd: None,
            cache_write_per_1m_usd: None,
        };
        let cost = pricing.cost_usd(&usage(1_000_000, 1_000_000));
        assert!((cost - 18.0).abs() < 1e-9);
    }

    #[test]
    fn tracker_warns_at_ratio_and_exceeds_at_limit() {
        let tracker = BudgetTracker::new(BudgetLimits {
            max_tokens: 1000,
            max_cost_usd: 100.0,
            warn_at_ratio: 0.8,
        });
        let pricing = Pricing::default();
        assert_eq!(tracker.record(&usage(500, 0), &pricing), BudgetStatus::Ok);
        assert_eq!(
            tracker.record(&usage(300, 0), &pricing),
            BudgetStatus::Warning
        );
        assert_eq!(
            tracker.record(&usage(200, 0), &pricing),
            BudgetStatus::Exceeded
        );
    }

    #[test]
    fn tracker_exceeds_on_cost_even_when_tokens_are_low() {
        let tracker = BudgetTracker::new(BudgetLimits {
            max_tokens: 1_000_000,
            max_cost_usd: 1.0,
            warn_at_ratio: 0.8,
        });
        let pricing = Pricing {
            input_per_1m_usd: 10.0,
            output_per_1m_usd: 0.0,
            cache_read_per_1m_usd: None,
            cache_write_per_1m_usd: None,
        };
        assert_eq!(
            tracker.record(&usage(100_000, 0), &pricing),
            BudgetStatus::Exceeded
        );
    }

    #[test]
    fn extending_limits_clears_exceeded_state() {
        let tracker = BudgetTracker::new(BudgetLimits {
            max_tokens: 100,
            max_cost_usd: 100.0,
            warn_at_ratio: 0.8,
        });
        let pricing = Pricing::default();
        assert_eq!(
            tracker.record(&usage(160, 0), &pricing),
            BudgetStatus::Exceeded
        );
        tracker.extend_limits(100, 0.0);
        assert_eq!(tracker.status(), BudgetStatus::Warning);
    }

    #[test]
    fn cache_writes_are_counted_and_priced() {
        let written = Usage {
            cache_creation_tokens: 1_000_000,
            ..Usage::default()
        };
        let mut pricing = Pricing {
            input_per_1m_usd: 4.0,
            ..Pricing::default()
        };
        assert!((pricing.cost_usd(&written) - 5.0).abs() < 1e-9);
        pricing.cache_write_per_1m_usd = Some(8.0);
        assert!((pricing.cost_usd(&written) - 8.0).abs() < 1e-9);

        let tracker = BudgetTracker::new(BudgetLimits::default());
        tracker.record(&written, &pricing);
        let snapshot = tracker.snapshot();
        assert_eq!(snapshot.cache_creation_tokens, 1_000_000);
        assert_eq!(snapshot.total_tokens(), 1_000_000);
        assert_eq!(written.total_tokens(), 1_000_000);
    }

    #[test]
    fn snapshots_without_cache_writes_still_deserialize() {
        let old = r#"{"input_tokens":1,"output_tokens":2,"cache_read_tokens":3,
            "estimated_cost_usd":0.0,"max_tokens":10,"max_cost_usd":1.0}"#;
        let snapshot: BudgetSnapshot = serde_json::from_str(old).unwrap();
        assert_eq!(snapshot.cache_creation_tokens, 0);
    }
}
