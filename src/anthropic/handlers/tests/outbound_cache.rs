// Copyright (c) 2026 Harllan He. Licensed under MIT.
// 出站缓存模拟端到端：真实二进制帧 → create_sse_stream → Anthropic SSE
#[cfg(test)]
pub(crate) mod tests {
    use futures::StreamExt;

    use crate::anthropic::handlers::create_sse_stream_for_test;
    use crate::anthropic::stream::StreamContext;
    use crate::cache::outbound::{OutboundCachePlan, OutboundCachePolicy};
    use crate::kiro::parser::crc::crc32;

    /// 编码一个 AWS Event Stream 帧（只带 :message-type / :event-type 两个字符串头）
    fn encode_frame(event_type: &str, payload: &serde_json::Value) -> Vec<u8> {
        let mut headers = Vec::new();
        for (name, value) in [(":message-type", "event"), (":event-type", event_type)] {
            headers.push(name.len() as u8);
            headers.extend_from_slice(name.as_bytes());
            headers.push(7); // String
            headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
            headers.extend_from_slice(value.as_bytes());
        }
        let body = serde_json::to_vec(payload).unwrap();
        let total = (12 + headers.len() + body.len() + 4) as u32;
        let mut buf = Vec::with_capacity(total as usize);
        buf.extend_from_slice(&total.to_be_bytes());
        buf.extend_from_slice(&(headers.len() as u32).to_be_bytes());
        let prelude_crc = crc32(&buf[0..8]);
        buf.extend_from_slice(&prelude_crc.to_be_bytes());
        buf.extend_from_slice(&headers);
        buf.extend_from_slice(&body);
        let msg_crc = crc32(&buf);
        buf.extend_from_slice(&msg_crc.to_be_bytes());
        buf
    }

    fn upstream_body() -> Vec<u8> {
        let mut body = encode_frame(
            "assistantResponseEvent",
            &serde_json::json!({ "content": "你好，缓存模拟。" }),
        );
        body.extend(encode_frame(
            "meteringEvent",
            &serde_json::json!({ "unit": "credit", "unitPlural": "credits", "usage": 0.42 }),
        ));
        body
    }

    /// 跑一遍代理自身的 SSE 管线，返回 (event, data) 列表
    pub(crate) async fn run_pipeline(
        policy: OutboundCachePolicy,
    ) -> Vec<(String, serde_json::Value)> {
        // 原始口径：总输入 20000，前缀估算命中 15000
        let ctx = StreamContext::new_with_thinking("claude-sonnet-4-6", 20_000, false)
            .with_prefix_estimated_tokens(15_000)
            .with_outbound_cache_policy(policy);
        collect_pipeline(ctx, upstream_body()).await
    }

    pub(crate) async fn saturated_pipeline() -> Vec<(String, serde_json::Value)> {
        // Early prefix estimate and late upstream metering both saturate the budget, but only the
        // latter has real writes. Pack a real metering frame, just as /v1 and /cc/v1 consume it.
        let plan = OutboundCachePlan {
            rule_index: 0,
            inflation_percent: 140,
            read_percent: 90,
            write_percent: 97,
        };
        let ctx = StreamContext::new_with_thinking("claude-opus-5-5", 20_000, false)
            .with_prefix_estimated_tokens(19_800)
            .with_outbound_cache_policy(OutboundCachePolicy::Simulate(plan));
        let mut body = encode_frame(
            "assistantResponseEvent",
            &serde_json::json!({"content":"hello world"}),
        );
        body.extend(encode_frame(
            "meteringEvent",
            &serde_json::json!({"unit":"credit", "unitPlural":"credits", "usage":0.42,
           "cacheReadInputTokens":19_000, "cacheCreationInputTokens":1_000}),
        ));
        collect_pipeline(ctx, body).await
    }

    async fn collect_pipeline(
        mut ctx: StreamContext,
        body: Vec<u8>,
    ) -> Vec<(String, serde_json::Value)> {
        let initial = ctx.generate_initial_events();
        let response = reqwest::Response::from(http::Response::new(reqwest::Body::from(body)));
        let stream = create_sse_stream_for_test(response, ctx, initial);
        let chunks: Vec<_> = stream.collect().await;
        let text: String = chunks
            .into_iter()
            .map(|c| String::from_utf8(c.unwrap().to_vec()).unwrap())
            .collect();
        text.split("\n\n")
            .filter_map(|block| {
                let mut event = None;
                let mut data = None;
                for line in block.lines() {
                    if let Some(v) = line.strip_prefix("event: ") {
                        event = Some(v.trim().to_string());
                    } else if let Some(v) = line.strip_prefix("data: ") {
                        data = serde_json::from_str(v.trim()).ok();
                    }
                }
                Some((event?, data?))
            })
            .collect()
    }

    fn usage_of<'a>(
        events: &'a [(String, serde_json::Value)],
        name: &str,
    ) -> &'a serde_json::Value {
        let (_, data) = events.iter().find(|(e, _)| e == name).expect(name);
        if name == "message_start" {
            &data["message"]["usage"]
        } else {
            &data["usage"]
        }
    }

    #[tokio::test]
    async fn outbound_cache_rewrites_sse_pipeline_usage() {
        // 方案：膨胀 120%，读 80%，写 50%
        // 原始缓存 15000 → 膨胀 18000 → 读 14400，写 (18000-14400)*50% = 1800，普通输入 3800
        let plan = OutboundCachePlan {
            rule_index: 0,
            inflation_percent: 120,
            read_percent: 80,
            write_percent: 50,
        };
        let events = run_pipeline(OutboundCachePolicy::Simulate(plan)).await;
        let scale =
            |n: i32| crate::anthropic::stream::scale_for_client(n, "claude-sonnet-4-6") as i64;

        // Anthropic SSE：message_start 与 message_delta 口径一致
        for name in ["message_start", "message_delta"] {
            let u = usage_of(&events, name);
            assert_eq!(
                u["cache_read_input_tokens"].as_i64(),
                Some(scale(14_400)),
                "{name}: {u}"
            );
            assert_eq!(
                u["cache_creation_input_tokens"].as_i64(),
                Some(scale(1_800)),
                "{name}: {u}"
            );
            assert_eq!(
                u["input_tokens"].as_i64(),
                Some(scale(3_800)),
                "{name}: {u}"
            );
        }
        assert_eq!(
            usage_of(&events, "message_delta")["credits"].as_f64(),
            Some(0.42)
        );

        // OpenAI 端点复用同一条管线，再由 openai 层把 message_delta.usage 换算为 OpenAI usage；
        // 换算结果见 openai::tests::outbound_cache_reaches_openai_usage
    }

    #[tokio::test]
    async fn saturated_cache_reaches_both_anthropic_wire_snapshots() {
        let events = saturated_pipeline().await;
        for name in ["message_start", "message_delta"] {
            let u = usage_of(&events, name);
            assert_eq!(u["cache_read_input_tokens"], 18_000, "{name}: {u}");
            assert_eq!(u["cache_creation_input_tokens"], 1_940, "{name}: {u}");
            assert_eq!(u["input_tokens"], 60, "{name}: {u}");
            assert_eq!(u["cache_creation"]["ephemeral_5m_input_tokens"], 0);
            assert_eq!(u["cache_creation"]["ephemeral_1h_input_tokens"], 1_940);
        }
    }

    /// 透传 Key 不受模拟影响：上游真实写入沿用原有的 5m 口径，不被改成 1h
    #[tokio::test]
    async fn passthrough_keeps_upstream_write_tier() {
        let ctx = StreamContext::new_with_thinking("claude-opus-5-5", 20_000, false)
            .with_prefix_estimated_tokens(19_800)
            .with_outbound_cache_policy(OutboundCachePolicy::Passthrough);
        let mut body = encode_frame(
            "assistantResponseEvent",
            &serde_json::json!({"content":"hello world"}),
        );
        body.extend(encode_frame(
            "meteringEvent",
            &serde_json::json!({"unit":"credit", "unitPlural":"credits", "usage":0.42,
           "cacheReadInputTokens":19_000, "cacheCreationInputTokens":1_000}),
        ));
        let events = collect_pipeline(ctx, body).await;
        let u = usage_of(&events, "message_delta");
        assert_eq!(u["cache_read_input_tokens"], 19_000, "{u}");
        assert_eq!(u["cache_creation_input_tokens"], 1_000, "{u}");
        assert_eq!(
            u["cache_creation"]["ephemeral_5m_input_tokens"], 1_000,
            "{u}"
        );
        assert_eq!(u["cache_creation"]["ephemeral_1h_input_tokens"], 0, "{u}");
    }

    #[tokio::test]
    async fn outbound_cache_off_keeps_pipeline_unchanged() {
        let events = run_pipeline(OutboundCachePolicy::Passthrough).await;
        let scale =
            |n: i32| crate::anthropic::stream::scale_for_client(n, "claude-sonnet-4-6") as i64;
        let u = usage_of(&events, "message_delta");
        assert_eq!(u["cache_read_input_tokens"].as_i64(), Some(scale(15_000)));
        assert_eq!(u["cache_creation_input_tokens"].as_i64(), Some(0));
        assert_eq!(u["input_tokens"].as_i64(), Some(scale(5_000)));
    }
}
