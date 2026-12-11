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
    // 模拟出的缓存写入一律按 1 小时 TTL 上报，与原始 5m/1h 拆分无关
    let u = plan.apply(
        total,
        raw.cache_read_input_tokens,
        raw.cache_creation_input_tokens,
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
    encode_displayed(displayed_cache(cache, model), output)
}

pub(super) fn displayed_cache(cache: PromptCacheUsage, model: &str) -> PromptCacheUsage {
    cache.scale_to(super::stream::scale_for_client(
        cache.total_input_tokens(),
        model,
    ))
}

/// The same scaled split is written to the response and the optional diagnostics snapshot.
pub(super) fn encode_displayed(u: PromptCacheUsage, output: i32) -> Value {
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

    /// 模拟写入不论原始 5m/1h 拆分如何，缩放前后都只出现在 1h 档，且两档之和等于写入
    #[test]
    fn simulated_writes_are_reported_as_1h_through_display_scaling() {
        let plan = crate::cache::outbound::OutboundCachePlan {
            rule_index: 0,
            inflation_percent: 100,
            read_percent: 50,
            write_percent: 100,
        };
        for (five_m, one_h) in [(300, 0), (0, 300), (120, 180)] {
            let raw = PromptCacheUsage {
                input_tokens: 700,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: five_m + one_h,
                cache_creation_5m_input_tokens: five_m,
                cache_creation_1h_input_tokens: one_h,
            };
            let u = outbound_usage(OutboundCachePolicy::Simulate(plan), 1000, raw, "json");
            assert_eq!(
                (u.cache_read_input_tokens, u.cache_creation_input_tokens),
                (150, 150)
            );
            assert_eq!(u.cache_creation_5m_input_tokens, 0);
            assert_eq!(u.cache_creation_1h_input_tokens, 150);
            for passthrough in [true, false] {
                let scaled = crate::anthropic::stream::scale_for_client_with(1000, passthrough);
                let j = encode_displayed(u.scale_to(scaled), 3);
                let w = j["cache_creation_input_tokens"].as_i64().unwrap();
                assert_eq!(j["cache_creation"]["ephemeral_5m_input_tokens"], 0, "{j}");
                assert_eq!(
                    j["cache_creation"]["ephemeral_1h_input_tokens"].as_i64(),
                    Some(w)
                );
            }
            // 透传保持原始拆分
            assert_eq!(
                outbound_usage(OutboundCachePolicy::Passthrough, 1000, raw, "json"),
                raw
            );
        }
    }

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
            let u = encode_displayed(plain.scale_to(scaled), 7);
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
            let u = encode_displayed(raw.scale_to(total), 7);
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
