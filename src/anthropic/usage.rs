// Copyright (c) 2026 Harllan He. Licensed under MIT.
//! Outbound-only accounting shared by Anthropic JSON, both SSE snapshots and the OpenAI adapters.
use crate::cache::{PromptCacheUsage, outbound::OutboundCachePolicy};
use serde_json::{Value, json};

pub(super) fn outbound_usage(
    policy: OutboundCachePolicy,
    total: i32,
    raw: PromptCacheUsage,
    phase: &'static str,
) -> PromptCacheUsage {
    let plan = match policy {
        OutboundCachePolicy::Passthrough => return raw,
        OutboundCachePolicy::PlainInput => return PromptCacheUsage::uncached(total),
        OutboundCachePolicy::Simulate(plan) => plan,
    };
    let one_hour_share = if raw.cache_creation_input_tokens > 0 {
        f64::from(raw.cache_creation_1h_input_tokens) / f64::from(raw.cache_creation_input_tokens)
    } else {
        0.0
    };
    let u = plan.apply(
        total,
        raw.cache_read_input_tokens,
        raw.cache_creation_input_tokens,
        one_hour_share,
    );
    // Only log numbers/phase, never request bodies. Start is provisional; log the authoritative split once.
    if phase != "message_start" {
        tracing::info!(
            "[outbound-cache] {} rule={} inflation={}% read={}% write={}% total={} raw_read={} raw_write={} → input={} cache_read={} cache_write={}",
            phase,
            plan.rule_index + 1,
            plan.inflation_percent,
            plan.read_percent,
            plan.write_percent,
            total,
            raw.cache_read_input_tokens,
            raw.cache_creation_input_tokens,
            u.input_tokens,
            u.cache_read_input_tokens,
            u.cache_creation_input_tokens
        );
    }
    u
}

/// Scale the total once: rounding individual buckets could increase the total and make 5m + 1h > creation.
pub(super) fn usage_json(cache: PromptCacheUsage, model: &str, output: i32) -> Value {
    let total = super::stream::scale_for_client(cache.total_input_tokens(), model);
    scaled_usage_json(cache, total, output)
}

fn scaled_usage_json(cache: PromptCacheUsage, total: i32, output: i32) -> Value {
    let u = cache.scale_to(total);
    json!({
        "input_tokens": u.input_tokens,
        "output_tokens": output,
        "cache_read_input_tokens": u.cache_read_input_tokens,
        "cache_creation_input_tokens": u.cache_creation_input_tokens,
        "cache_creation": {
            "ephemeral_5m_input_tokens": u.cache_creation_5m_input_tokens,
            "ephemeral_1h_input_tokens": u.cache_creation_1h_input_tokens
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_input_preserves_scaled_totals_and_clears_both_nonzero_tiers() {
        let raw = PromptCacheUsage {
            input_tokens: 17,
            cache_read_input_tokens: 43,
            cache_creation_input_tokens: 41,
            cache_creation_5m_input_tokens: 22,
            cache_creation_1h_input_tokens: 19,
        };
        let total = raw.total_input_tokens();
        let plain = outbound_usage(OutboundCachePolicy::PlainInput, total, raw, "json");
        for passthrough in [true, false] {
            let scaled = crate::anthropic::stream::scale_for_client_with(total, passthrough);
            let u = scaled_usage_json(plain, scaled, 7);
            assert_eq!(u["input_tokens"], scaled);
            assert_eq!(u["output_tokens"], 7);
            assert_eq!(u["cache_read_input_tokens"], 0);
            assert_eq!(u["cache_creation_input_tokens"], 0);
            assert_eq!(u["cache_creation"]["ephemeral_5m_input_tokens"], 0);
            assert_eq!(u["cache_creation"]["ephemeral_1h_input_tokens"], 0);
        }
    }

    #[test]
    fn scaled_wire_totals_and_creation_tiers_do_not_gain_rounding_tokens() {
        let raw = PromptCacheUsage {
            input_tokens: 2,
            cache_read_input_tokens: 2,
            cache_creation_input_tokens: 4,
            cache_creation_5m_input_tokens: 2,
            cache_creation_1h_input_tokens: 2,
        };
        for mode in [false, true] {
            let total =
                crate::anthropic::stream::scale_for_client_with(raw.total_input_tokens(), mode);
            let u = scaled_usage_json(raw, total, 7);
            let n = |key: &str| u[key].as_i64().unwrap();
            assert_eq!(
                n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens"),
                i64::from(total)
            );
            let cc = &u["cache_creation"];
            assert_eq!(
                cc["ephemeral_5m_input_tokens"].as_i64().unwrap()
                    + cc["ephemeral_1h_input_tokens"].as_i64().unwrap(),
                n("cache_creation_input_tokens")
            );
            assert_eq!(n("output_tokens"), 7);
        }
    }
}
