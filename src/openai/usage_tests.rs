// Copyright (c) 2026 Harllan He. Licensed under MIT.
//! Exercise the same SSE body parser and protocol serializers used by the HTTP endpoints.
use super::*;
use crate::cache::{
    PromptCacheUsage,
    outbound::{OutboundCachePlan, OutboundCachePolicy},
};

async fn wire(events: &[(&str, Value)], converter: Box<dyn StreamConverter + Send>) -> String {
    let mut data = String::new();
    for (name, value) in events {
        data.push_str(&format!("event: {name}\r\ndata: {value}\r\n\r\n"));
    }
    // Arbitrary transport boundaries must not change usage accounting.
    let chunks: Vec<_> = data
        .as_bytes()
        .chunks(13)
        .map(|c| Ok::<_, std::io::Error>(Bytes::copy_from_slice(c)))
        .collect();
    let upstream = Body::from_stream(futures::stream::iter(chunks));
    let response = stream_openai_response(upstream, converter);
    String::from_utf8(read_body(response.into_body()).await.to_vec()).unwrap()
}

fn frames(sse: &str) -> Vec<Value> {
    sse.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

fn responses(compaction: bool) -> ResponsesStreamConverter {
    if compaction {
        ResponsesStreamConverter::new_compaction("client", Default::default())
    } else {
        ResponsesStreamConverter::new("client", Default::default())
    }
}

#[tokio::test]
async fn split_cumulative_usage_survives_both_openai_wire_formats() {
    let start = json!({"input_tokens":20, "cache_creation_input_tokens":30, "cache_read_input_tokens":50, "output_tokens":1});
    for (last, reason, input, read, write, out) in [
        (json!({"output_tokens":7}), "end_turn", 100, 50, 30, 7),
        (
            json!({"input_tokens":null,"cache_read_input_tokens":0,"output_tokens":0}),
            "max_tokens",
            50,
            0,
            30,
            0,
        ),
        (
            json!({"input_tokens":2,"cache_creation_input_tokens":8,"cache_read_input_tokens":10,"output_tokens":3}),
            "tool_use",
            20,
            10,
            8,
            3,
        ),
    ] {
        let events = [
            ("message_start", json!({"message":{"usage":start}})),
            ("message_delta", json!({"usage":{"output_tokens":2}})),
            (
                "message_delta",
                json!({"delta":{"stop_reason":reason},"usage":last}),
            ),
            ("message_stop", json!({})),
        ];
        let sse = wire(&events, Box::new(ChatStreamConverter::new("client", true))).await;
        assert!(sse.ends_with("data: [DONE]\n\n"));
        let chat = frames(&sse);
        let (usage_chunk, rest) = chat.split_last().unwrap();
        assert!(rest.iter().all(|f| f.get("usage") == Some(&Value::Null)));
        assert_eq!(usage_chunk["choices"], json!([]));
        assert_eq!(
            usage_chunk["usage"],
            json!({"prompt_tokens":input,"completion_tokens":out,"total_tokens":input+out,"prompt_tokens_details":{"cached_tokens":read,"cache_write_tokens":write}})
        );

        let resp = frames(&wire(&events, Box::new(responses(false))).await);
        assert!(
            resp.iter()
                .take(2)
                .all(|f| f["response"]["usage"].is_null())
        );
        let end = resp.last().unwrap();
        assert_eq!(
            end["type"],
            if reason == "max_tokens" {
                "response.incomplete"
            } else {
                "response.completed"
            }
        );
        assert_eq!(
            end["response"]["usage"],
            json!({"input_tokens":input,"output_tokens":out,"total_tokens":input+out,"input_tokens_details":{"cached_tokens":read,"cache_write_tokens":write}})
        );
    }
}

#[tokio::test]
async fn start_only_compaction_opt_out_and_errors() {
    let start = (
        "message_start",
        json!({"message":{"usage":{"input_tokens":1,"cache_read_input_tokens":9,"output_tokens":0}}}),
    );
    let stop = ("message_stop", json!({}));
    let normal = [start.clone(), stop.clone()];
    let chat = frames(&wire(&normal, Box::new(ChatStreamConverter::new("client", false))).await);
    assert!(chat.iter().all(|f| f.get("usage").is_none()));
    let resp = frames(&wire(&normal, Box::new(responses(true))).await);
    let end = &resp.last().unwrap()["response"];
    assert_eq!(end["usage"]["input_tokens_details"]["cached_tokens"], 9);
    assert_eq!(end["usage"]["total_tokens"], 10);
    assert_eq!(end["output"][0]["type"], "compaction");
    let missing = frames(&wire(std::slice::from_ref(&stop), Box::new(responses(false))).await);
    assert!(missing.last().unwrap()["response"]["usage"].is_null());
    let failed = [
        start,
        (
            "error",
            json!({"error":{"type":"overloaded_error","message":"interrupted"}}),
        ),
        stop,
    ];
    let chat = frames(&wire(&failed, Box::new(ChatStreamConverter::new("client", true))).await);
    assert!(chat.last().unwrap().get("error").is_some());
    assert!(!chat.iter().any(|f| f["usage"].is_object()));
    let resp = frames(&wire(&failed, Box::new(responses(false))).await);
    assert_eq!(resp.last().unwrap()["type"], "error");
    assert!(!resp.iter().any(|f| f["type"] == "response.completed"));
}

#[test]
fn nonstream_rewrite_reaches_chat_responses_and_compaction_once() {
    let model = "claude-sonnet-4-6";
    let config = |read, write, inflation| {
        OutboundCachePolicy::Simulate(OutboundCachePlan {
            rule_index: 0,
            read_percent: read,
            write_percent: write,
            inflation_percent: inflation,
        })
    };
    let scale = |n: i64| {
        if crate::anthropic::client_token_passthrough_enabled() {
            n
        } else {
            (n as f64 * 0.6657).ceil() as i64
        }
    };
    for (raw_read, raw_write, plan, expected_read, expected_write) in [
        (500, 200, OutboundCachePolicy::Passthrough, 500, 200), // simulation off
        (500, 200, config(50, 50, 100), 350, 175),              // mixed reads and writes
        (0, 700, config(100, 100, 100), 700, 0),                // all original cache was a write
        (500, 200, config(0, 100, 100), 0, 700),                // outbound writes are not hits
        (500, 200, config(100, 100, 1000), 1000, 0),            // inflation clamps to total
        (950, 50, config(90, 97, 140), 900, 97), // inflation saturates, must not starve creation
        (950, 50, config(0, 0, 140), 0, 0),      // enabled zero row is distinct from disabled
        (400, 100, OutboundCachePolicy::PlainInput, 0, 0), // includes 5m and 1h writes
        (0, 0, config(100, 100, 1000), 0, 0),    // no cache to rewrite
    ] {
        let usage = PromptCacheUsage {
            input_tokens: 1000 - raw_read - raw_write,
            cache_read_input_tokens: raw_read,
            cache_creation_input_tokens: raw_write,
            cache_creation_5m_input_tokens: raw_write / 2,
            cache_creation_1h_input_tokens: raw_write - raw_write / 2,
        };
        let client = crate::anthropic::handlers::client_usage_json(plan, 1000, usage, model, 7);
        let message = json!({"content":[{"type":"text","text":"summary"}], "usage":client});
        let cached = scale(expected_read);
        let input = cached + scale(expected_write) + scale(1000 - expected_read - expected_write);
        let chat = chat_response::convert_non_stream(&message, model);
        assert_eq!(
            chat["usage"],
            json!({"prompt_tokens":input,"completion_tokens":7,"total_tokens":input+7,"prompt_tokens_details":{"cached_tokens":cached,"cache_write_tokens":scale(expected_write)}})
        );
        for resp in [
            responses_response::convert_non_stream(
                &message,
                model,
                &Default::default(),
                &Default::default(),
            ),
            responses_response::convert_non_stream_compaction(
                &message,
                model,
                &Default::default(),
                &Default::default(),
            ),
        ] {
            assert_eq!(
                resp["usage"],
                json!({"input_tokens":input,"output_tokens":7,"total_tokens":input+7,"input_tokens_details":{"cached_tokens":cached,"cache_write_tokens":scale(expected_write)}})
            );
        }
    }
}

#[tokio::test]
async fn saturated_anthropic_stream_preserves_write_in_both_openai_totals() {
    let events =
        crate::anthropic::handlers::tests::outbound_cache::tests::saturated_pipeline().await;
    let borrowed: Vec<_> = events
        .iter()
        .map(|(name, data)| (name.as_str(), data.clone()))
        .collect();
    let chat = frames(
        &wire(
            &borrowed,
            Box::new(ChatStreamConverter::new("client", true)),
        )
        .await,
    );
    let u = &chat.last().unwrap()["usage"];
    assert_eq!(u["prompt_tokens"], 20_000);
    assert_eq!(u["prompt_tokens_details"]["cached_tokens"], 18_000);
    for compact in [false, true] {
        let resp = frames(&wire(&borrowed, Box::new(responses(compact))).await);
        let u = &resp.last().unwrap()["response"]["usage"];
        assert_eq!(u["input_tokens"], 20_000);
        assert_eq!(u["input_tokens_details"]["cached_tokens"], 18_000);
    }
}

#[tokio::test]
async fn openai_requests_reuse_committed_prefix_without_modifying_local_accounting() {
    use crate::cache::breakpoint::{BreakpointCache, CacheAccounting};
    let model = "claude-sonnet-4-6";
    let chat = chat_request::convert(
        &json!({"model":model,"messages":[{"role":"user","content":"hello"}]}),
    )
    .unwrap();
    let resp = responses_request::convert(&json!({"model":model,"input":"hello"})).unwrap();
    for body in [chat.anthropic_body, resp.anthropic_body] {
        let plain: Value =
            serde_json::from_slice(&anthropic_request_bytes(body.clone(), false)).unwrap();
        assert!(plain.get("cache_control").is_none());
        let bytes = anthropic_request_bytes(body, true);
        let cache = std::sync::Arc::new(BreakpointCache::new(1, None));
        for cached in [false, true] {
            let acc = CacheAccounting::from_request(
                &cache,
                bytes.clone(),
                "key:1".into(),
                model.into(),
                None,
            )
            .await
            .unwrap();
            let original = acc.usage_for(100);
            assert_eq!(
                original.cache_read_input_tokens,
                if cached { 100 } else { 0 }
            );
            assert_eq!(
                original.cache_creation_input_tokens,
                if cached { 0 } else { 100 }
            );
            let plan = OutboundCachePlan {
                rule_index: 0,
                inflation_percent: 100,
                read_percent: 75,
                write_percent: 100,
            };
            let displayed = crate::anthropic::handlers::client_usage_json(
                OutboundCachePolicy::Simulate(plan),
                100,
                original,
                model,
                0,
            );
            let converted = chat_response::convert_non_stream(&json!({"usage":displayed}), model);
            assert_eq!(
                converted["usage"]["prompt_tokens_details"]["cached_tokens"],
                displayed["cache_read_input_tokens"]
            );
            assert_eq!(acc.usage_for(100), original);
            acc.commit();
        }
    }
}
