use agenttop::model::CallUsage;
use agenttop::pricing::{BurnRateTracker, price_call, price_calls};

#[test]
fn per_call_pricing_matches_claude_openai_gemini_and_cache_savings() {
    let claude_call = CallUsage {
        model: "claude-sonnet-4-5".into(),
        model_provider: "anthropic".into(),
        uncached_input_tokens: 10_000,
        output_tokens: 2_000,
        cache_read_tokens: 80_000,
        cache_write_tokens: 5_000,
        reasoning_tokens: 0,
    };
    let c = price_call(&claude_call);
    assert!(
        c.pricing_matched,
        "claude-sonnet-4-5 should match bundled DB"
    );
    assert!(c.total_usd > 0.0);
    assert!(
        c.cache_savings_usd > 0.0,
        "cache_read_tokens=80k must yield positive cache_savings_usd"
    );

    // Exact counterfactual check: actual + savings MUST equal calling without cache_read
    // using the SAME total input (10k + 80k + 5k = 95k -> uncached=90k, cache_write=5k, cache_read=0)!
    let counterfactual_call = CallUsage {
        model: "claude-sonnet-4-5".into(),
        model_provider: "anthropic".into(),
        uncached_input_tokens: 90_000,
        output_tokens: 2_000,
        cache_read_tokens: 0,
        cache_write_tokens: 5_000,
        reasoning_tokens: 0,
    };
    let cf = price_call(&counterfactual_call);
    assert!(
        ((c.total_usd + c.cache_savings_usd) - cf.total_usd).abs() < 1e-6,
        "Counterfactual cache savings must match exact uncached total without double-adding cache_read"
    );

    // OpenAI GPT-5 / o3 & Google Gemini
    let openai_call = CallUsage {
        model: "gpt-5".into(),
        model_provider: "openai".into(),
        uncached_input_tokens: 15_000,
        output_tokens: 3_000,
        cache_read_tokens: 45_000,
        cache_write_tokens: 0,
        reasoning_tokens: 1_000,
    };
    let oc = price_call(&openai_call);
    assert!(oc.pricing_matched);
    assert!(oc.total_usd > 0.0);
    assert!(oc.cache_savings_usd > 0.0);

    let gemini_call = CallUsage {
        model: "gemini-2.5-pro".into(),
        model_provider: "google".into(),
        uncached_input_tokens: 20_000,
        output_tokens: 2_000,
        cache_read_tokens: 50_000,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
    };
    let gc = price_call(&gemini_call);
    assert!(gc.pricing_matched);
    assert!(gc.total_usd > 0.0);
}

#[test]
fn per_call_tiered_pricing_avoids_multi_turn_overcharge() {
    // 5 turns of 80k input each = 400k total input, but EVERY individual call is < 200k tier!
    let single = CallUsage {
        model: "claude-sonnet-4-5".into(),
        model_provider: "anthropic".into(),
        uncached_input_tokens: 80_000,
        output_tokens: 1_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
    };
    let per_call_5 = price_calls(&[
        single.clone(),
        single.clone(),
        single.clone(),
        single.clone(),
        single.clone(),
    ]);
    let naive_agg = price_call(&CallUsage {
        uncached_input_tokens: 400_000,
        output_tokens: 5_000,
        ..single
    });
    assert!(
        per_call_5.total_usd <= naive_agg.total_usd + 1e-9,
        "Per-call pricing ({}) must never exceed tiered aggregate ({})",
        per_call_5.total_usd,
        naive_agg.total_usd
    );
}

#[test]
fn claude_exclusive_vs_copilot_inclusive_normalization_identical() {
    // Claude reports exclusive input=5000, cache_read=40000, cache_write=5000
    let claude = CallUsage {
        model: "claude-sonnet-4-5".into(),
        model_provider: "anthropic".into(),
        uncached_input_tokens: 5_000,
        output_tokens: 1_000,
        cache_read_tokens: 40_000,
        cache_write_tokens: 5_000,
        reasoning_tokens: 0,
    };
    // Copilot reports inclusive input=50000, cache_read=40000, cache_write=5000 -> uncached=5000
    let copilot_raw_in = 50_000u64;
    let copilot_cr = 40_000u64;
    let copilot_cw = 5_000u64;
    let copilot = CallUsage {
        model: "claude-sonnet-4-5".into(),
        model_provider: String::new(),
        uncached_input_tokens: copilot_raw_in.saturating_sub(copilot_cr + copilot_cw),
        output_tokens: 1_000,
        cache_read_tokens: copilot_cr,
        cache_write_tokens: copilot_cw,
        reasoning_tokens: 0,
    };

    let c1 = price_call(&claude);
    let c2 = price_call(&copilot);
    assert!((c1.total_usd - c2.total_usd).abs() < 1e-9);
    assert!((c1.cache_savings_usd - c2.cache_savings_usd).abs() < 1e-9);
}

#[test]
fn unknown_model_fallback_and_burn_rate_tracker() {
    let unknown = CallUsage {
        model: "totally-nonexistent-local-llm-9999".into(),
        model_provider: "custom".into(),
        uncached_input_tokens: 5_000,
        output_tokens: 1_000,
        ..Default::default()
    };
    let res = price_call(&unknown);
    assert!(!res.pricing_matched);
    assert_eq!(res.total_usd, 0.0);

    let mut tracker = BurnRateTracker::new(5 * 60 * 1000);
    // First sample -> 0.0 $/hr
    assert_eq!(tracker.record("s1", 100_000, 1.00), 0.0);
    // +$0.50 over 60 seconds -> $30.00/hr
    let rate = tracker.record("s1", 160_000, 1.50);
    assert!((rate - 30.0).abs() < 0.01, "Expected ~$30/hr, got {rate}");
}
