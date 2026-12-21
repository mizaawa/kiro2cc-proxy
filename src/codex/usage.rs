// Copyright (c) 2026 Harllan He. Licensed under MIT.
//! 直连请求的缓存拆分仅用于客户端和用量详情；账号与费用仍使用原始 TokenUsage。
use super::upstream::TokenUsage;
use crate::cache::{PromptCacheUsage, outbound::OutboundCachePolicy};
use serde_json::{Value, json};

impl TokenUsage {
    pub(super) fn cache_details(
        self,
        policy: OutboundCachePolicy,
    ) -> Option<(PromptCacheUsage, PromptCacheUsage)> {
        let total = i32::try_from(self.input).ok()?;
        let read = self.cached.min(self.input) as i32;
        let raw = PromptCacheUsage {
            input_tokens: total - read,
            cache_read_input_tokens: read,
            ..Default::default()
        };
        let displayed = match policy {
            OutboundCachePolicy::Passthrough => return None,
            OutboundCachePolicy::PlainInput => PromptCacheUsage::uncached(total),
            OutboundCachePolicy::Simulate(plan) => plan.apply(total, read, 0),
        };
        Some((raw, displayed))
    }

    pub(super) fn write_cache(self, details: &mut Value, policy: OutboundCachePolicy) {
        if let Some((_, shown)) = self.cache_details(policy) {
            if !details.is_object() {
                *details = json!({});
            }
            details["cached_tokens"] = json!(shown.cache_read_input_tokens);
            details["cache_write_tokens"] = json!(shown.cache_creation_input_tokens);
        }
    }
}

pub(super) fn write_response_cache(response: &mut Value, policy: OutboundCachePolicy) {
    if policy == OutboundCachePolicy::Passthrough || !response["usage"]["input_tokens"].is_u64() {
        return;
    }
    let usage = &mut response["usage"];
    TokenUsage::from_response_usage(usage).write_cache(&mut usage["input_tokens_details"], policy);
}

pub(super) fn client_response(response: &Value, policy: OutboundCachePolicy) -> Value {
    let mut client = response.clone();
    write_response_cache(&mut client, policy);
    client
}
