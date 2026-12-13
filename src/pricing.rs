use std::collections::{HashMap, VecDeque};

use genai_prices::{Calculator, PriceRequest, Usage, UsageKey};

use crate::model::{CallUsage, CostBreakdown};

fn calculator() -> &'static Calculator {
    Calculator::bundled()
}

/// Normalize `(agent_provider_hint, raw_model)` to `(genai_prices_provider_id, cleaned_model)`.
pub fn normalize_model_and_provider(
    provider_hint: &str,
    raw_model: &str,
) -> (Option<&'static str>, String) {
    let trimmed = raw_model.trim();
    if trimmed.is_empty() {
        return (None, String::new());
    }

    // Handle "provider/model" forms (e.g. OpenCode or OpenRouter style)
    let (prefix_provider, model_part) = if let Some((p, m)) = trimmed.split_once('/') {
        (Some(p.trim().to_ascii_lowercase()), m.trim().to_string())
    } else {
        (None, trimmed.to_string())
    };

    let lower_model = model_part.to_ascii_lowercase();
    let lower_hint = provider_hint.trim().to_ascii_lowercase();

    let resolved_provider = match prefix_provider.as_deref().or(if lower_hint.is_empty() {
        None
    } else {
        Some(lower_hint.as_str())
    }) {
        Some("anthropic" | "claude") => Some("anthropic"),
        Some("openai" | "codex") => Some("openai"),
        Some("google" | "gemini" | "google-vertex") => Some("google"),
        Some("xai" | "x-ai" | "grok") => Some("xai"),
        Some("deepseek") => Some("deepseek"),
        Some("mistral") => Some("mistral"),
        _ => infer_provider_from_model(&lower_model),
    };

    (resolved_provider, model_part)
}

fn infer_provider_from_model(lower_model: &str) -> Option<&'static str> {
    if lower_model.starts_with("claude") {
        Some("anthropic")
    } else if lower_model.starts_with("gpt-")
        || lower_model.starts_with("o1")
        || lower_model.starts_with("o3")
        || lower_model.starts_with("o4")
        || lower_model.contains("codex")
    {
        Some("openai")
    } else if lower_model.starts_with("gemini") {
        Some("google")
    } else if lower_model.starts_with("grok") {
        Some("xai")
    } else if lower_model.starts_with("deepseek") {
        Some("deepseek")
    } else {
        None
    }
}

/// Price a single canonical `CallUsage` offline via bundled `genai-prices 0.3.0`.
///
/// Follows the Section 11 Amendment #2 specification strictly:
/// - `INPUT_TOKENS` = `uncached_input + cache_read + cache_write`
/// - `OUTPUT_TOKENS` = `output_tokens.max(reasoning_tokens)`
/// - Optional keys (`CACHE_READ_TOKENS`, `CACHE_WRITE_TOKENS`, `OUTPUT_REASONING_TOKENS`)
///   are omitted when zero.
/// - Counterfactual `without_cache_reads` passes the EXACT SAME `INPUT_TOKENS = total_input`
///   and simply omits `CACHE_READ_TOKENS` (never double-adding `cache_read_tokens`).
pub fn price_call(call: &CallUsage) -> CostBreakdown {
    if call.model.trim().is_empty() || call.is_empty() {
        return CostBreakdown::default();
    }

    let (provider_id, normalized_model) =
        normalize_model_and_provider(&call.model_provider, &call.model);
    if normalized_model.is_empty() {
        return CostBreakdown::default();
    }

    let total_input = call.total_input_tokens();
    let total_output = call.output_tokens.max(call.reasoning_tokens);

    let mut actual_usage = Usage::new();
    if total_input > 0 {
        actual_usage.insert(UsageKey::INPUT_TOKENS, total_input as f64);
    }
    if total_output > 0 {
        actual_usage.insert(UsageKey::OUTPUT_TOKENS, total_output as f64);
    }
    if call.cache_read_tokens > 0 {
        actual_usage.insert(UsageKey::CACHE_READ_TOKENS, call.cache_read_tokens as f64);
    }
    if call.cache_write_tokens > 0 {
        actual_usage.insert(UsageKey::CACHE_WRITE_TOKENS, call.cache_write_tokens as f64);
    }
    if call.reasoning_tokens > 0 {
        actual_usage.insert(
            UsageKey::OUTPUT_REASONING_TOKENS,
            call.reasoning_tokens as f64,
        );
    }

    let calc = calculator();
    let actual_res = calculate_with_fallback(calc, &normalized_model, provider_id, &actual_usage);

    let Ok(actual) = actual_res else {
        tracing::debug!(
            model = %call.model,
            provider = %call.model_provider,
            "Model not matched in bundled genai-prices database"
        );
        return CostBreakdown::default();
    };

    let cache_savings_usd = if call.cache_read_tokens > 0 {
        let mut counterfactual_usage = Usage::new();
        if total_input > 0 {
            counterfactual_usage.insert(UsageKey::INPUT_TOKENS, total_input as f64);
        }
        if total_output > 0 {
            counterfactual_usage.insert(UsageKey::OUTPUT_TOKENS, total_output as f64);
        }
        if call.cache_write_tokens > 0 {
            counterfactual_usage
                .insert(UsageKey::CACHE_WRITE_TOKENS, call.cache_write_tokens as f64);
        }
        if call.reasoning_tokens > 0 {
            counterfactual_usage.insert(
                UsageKey::OUTPUT_REASONING_TOKENS,
                call.reasoning_tokens as f64,
            );
        }

        calculate_with_fallback(
            calc,
            &normalized_model,
            Some(actual.provider_id.as_str()),
            &counterfactual_usage,
        )
        .map(|cf| (cf.total_price - actual.total_price).max(0.0))
        .unwrap_or(0.0)
    } else {
        0.0
    };

    CostBreakdown {
        input_usd: actual.input_price.max(0.0),
        output_usd: actual.output_price.max(0.0),
        total_usd: actual.total_price.max(0.0),
        cache_savings_usd,
        burn_rate_usd_per_hour: 0.0,
        pricing_matched: true,
        matched_model_id: Some(actual.model_id),
    }
}

fn calculate_with_fallback(
    calc: &Calculator,
    model: &str,
    provider_id: Option<&str>,
    usage: &Usage,
) -> genai_prices::Result<genai_prices::PriceCalculation> {
    if let Some(pid) = provider_id {
        let req = PriceRequest::new(model, usage).with_provider_id(pid);
        if let Ok(res) = calc.calculate(&req) {
            return Ok(res);
        }
    }
    let req = PriceRequest::new(model, usage);
    calc.calculate(&req)
}

/// Sum per-call pricing across a slice of calls.
pub fn price_calls(calls: &[CallUsage]) -> CostBreakdown {
    let mut total = CostBreakdown::default();
    for call in calls {
        let c = price_call(call);
        total.add_assign(&c);
    }
    total
}

/// Rolling 5-minute window USD burn-rate (`$/hr`) tracker.
#[derive(Debug, Default)]
pub struct BurnRateTracker {
    window_ms: u64,
    series: HashMap<String, VecDeque<(u64, f64)>>,
}

impl BurnRateTracker {
    pub const DEFAULT_WINDOW_MS: u64 = 5 * 60 * 1000;

    pub fn new(window_ms: u64) -> Self {
        Self {
            window_ms: window_ms.max(1000),
            series: HashMap::new(),
        }
    }

    pub fn record(&mut self, key: &str, timestamp_ms: u64, cumulative_usd: f64) -> f64 {
        let entry = self.series.entry(key.to_string()).or_default();
        if let Some(&(last_ts, last_val)) = entry.back() {
            if timestamp_ms < last_ts {
                entry.clear();
            } else if timestamp_ms == last_ts {
                if (cumulative_usd - last_val).abs() > f64::EPSILON
                    && let Some(back) = entry.back_mut()
                {
                    back.1 = cumulative_usd;
                }
                return Self::compute_rate(entry);
            }
        }
        entry.push_back((timestamp_ms, cumulative_usd));
        let cutoff = timestamp_ms.saturating_sub(self.window_ms);
        while entry.len() > 2 && entry.front().is_some_and(|&(ts, _)| ts < cutoff) {
            entry.pop_front();
        }
        Self::compute_rate(entry)
    }

    pub fn retain_keys(&mut self, active: &std::collections::HashSet<String>) {
        self.series
            .retain(|k, _| k == "__global__" || active.contains(k));
    }

    fn compute_rate(samples: &VecDeque<(u64, f64)>) -> f64 {
        if samples.len() < 2 {
            return 0.0;
        }
        let Some(&(first_ts, first_usd)) = samples.front() else {
            return 0.0;
        };
        let Some(&(last_ts, last_usd)) = samples.back() else {
            return 0.0;
        };
        let delta_usd = last_usd - first_usd;
        if delta_usd <= 0.0 || last_ts <= first_ts {
            return 0.0;
        }
        let elapsed_secs = ((last_ts - first_ts) as f64 / 1000.0).max(1.0);
        (delta_usd / elapsed_secs) * 3600.0
    }
}

/// Return known context window size in tokens for popular models (December 2026).
pub fn context_window_for_model(model: &str) -> u64 {
    let m = model.to_ascii_lowercase();
    if m.contains("[1m]") || m.contains("1m") {
        return 1_000_000;
    }
    if m.contains("gemini-2")
        || m.contains("gemini-3")
        || m.contains("gemini-4")
        || m.contains("gemini-1.5")
    {
        return 1_000_000;
    }
    if m.contains("gpt-5.3") || m.contains("gpt-5.4") || m.contains("gpt-5") {
        return 400_000;
    }
    if m.contains("gpt-4.1") {
        return 1_000_000;
    }
    if m.contains("gpt-4o") || m.contains("gpt-4-turbo") {
        return 128_000;
    }
    if m.contains("o3") || m.contains("o4") || m.contains("o1") {
        return 200_000;
    }
    if m.contains("claude") {
        return 200_000;
    }
    if m.contains("grok-4") {
        return 256_000;
    }
    if m.contains("deepseek") {
        return 128_000;
    }
    200_000
}
