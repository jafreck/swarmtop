use serde::{Deserialize, Serialize};

/// Canonical per-session token usage:
/// - `input_tokens`: uncached input tokens only (never double-includes cache_read or cache_write)
/// - `output_tokens`: total output tokens (inclusive of `reasoning_tokens`)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub subagent_tokens_included: bool,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    pub fn active_billed_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    pub fn add_call(&mut self, call: &CallUsage) {
        self.input_tokens = self.input_tokens.saturating_add(call.uncached_input_tokens);
        self.output_tokens = self
            .output_tokens
            .saturating_add(call.output_tokens.max(call.reasoning_tokens));
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(call.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(call.cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(call.reasoning_tokens);
    }

    pub fn sub_call(&mut self, call: &CallUsage) {
        self.input_tokens = self.input_tokens.saturating_sub(call.uncached_input_tokens);
        self.output_tokens = self
            .output_tokens
            .saturating_sub(call.output_tokens.max(call.reasoning_tokens));
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_sub(call.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_sub(call.cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_sub(call.reasoning_tokens);
    }
}

/// Canonical single API call usage, priced individually against `genai-prices`
/// so >200K tiered thresholds apply per-call rather than over multi-turn aggregates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallUsage {
    pub model: String,
    pub model_provider: String,
    pub uncached_input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
}

impl CallUsage {
    pub fn total_input_tokens(&self) -> u64 {
        self.uncached_input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    pub fn is_empty(&self) -> bool {
        self.uncached_input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_write_tokens == 0
            && self.reasoning_tokens == 0
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CostBreakdown {
    pub input_usd: f64,
    pub output_usd: f64,
    pub total_usd: f64,
    pub cache_savings_usd: f64,
    pub burn_rate_usd_per_hour: f64,
    pub pricing_matched: bool,
    pub matched_model_id: Option<String>,
}

impl CostBreakdown {
    pub fn add_assign(&mut self, other: &CostBreakdown) {
        self.input_usd += other.input_usd;
        self.output_usd += other.output_usd;
        self.total_usd += other.total_usd;
        self.cache_savings_usd += other.cache_savings_usd;
        if other.pricing_matched {
            self.pricing_matched = true;
            if self.matched_model_id.is_none() {
                self.matched_model_id = other.matched_model_id.clone();
            }
        }
    }

    pub fn sub_assign(&mut self, other: &CostBreakdown) {
        self.input_usd = (self.input_usd - other.input_usd).max(0.0);
        self.output_usd = (self.output_usd - other.output_usd).max(0.0);
        self.total_usd = (self.total_usd - other.total_usd).max(0.0);
        self.cache_savings_usd = (self.cache_savings_usd - other.cache_savings_usd).max(0.0);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaInfo {
    pub source: String,
    pub primary: Option<QuotaWindow>,
    pub secondary: Option<QuotaWindow>,
    pub updated_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub used_percent: f64,
    pub resets_at_ms: Option<u64>,
    pub window_minutes: u64,
}
