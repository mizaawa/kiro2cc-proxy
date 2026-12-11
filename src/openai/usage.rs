// Copyright (c) 2026 Harllan He. Licensed under MIT.
//! 已按出站规则处理过的 Anthropic usage → OpenAI。这里只做协议换算，不再抽规则。

use serde_json::{Value, json};

/// Anthropic 的输入三项互斥；OpenAI 报含缓存的总输入，并且只有读取算命中。
/// SSE 的 usage 是分字段的累积快照，不是要相加的增量：末帧可能只有 output_tokens。
#[derive(Default)]
pub(super) struct Usage {
    input: i64,
    read: i64,
    creation: i64,
    output: i64,
    observed: bool,
}

impl Usage {
    pub(super) fn from_message(message: &Value) -> Self {
        let mut usage = Self::default();
        usage.update(message.get("usage"));
        usage
    }

    pub(super) fn update(&mut self, usage: Option<&Value>) {
        let Some(usage) = usage else { return };
        for (field, dest) in [
            ("input_tokens", &mut self.input),
            ("cache_read_input_tokens", &mut self.read),
            ("cache_creation_input_tokens", &mut self.creation),
            ("output_tokens", &mut self.output),
        ] {
            // 0 是有效终值；缺失或 null 不覆盖前一帧。cache_creation 的 TTL 明细不能重复相加。
            if let Some(n) = usage.get(field).and_then(Value::as_i64).filter(|n| *n >= 0) {
                *dest = n;
                self.observed = true;
            }
        }
    }

    fn input_total(&self) -> i64 {
        self.input
            .saturating_add(self.read)
            .saturating_add(self.creation)
    }

    pub(super) fn chat(&self) -> Value {
        let input = self.input_total();
        json!({
            "prompt_tokens": input,
            "completion_tokens": self.output,
            "total_tokens": input.saturating_add(self.output),
            "prompt_tokens_details": {"cached_tokens": self.read, "cache_write_tokens": self.creation},
        })
    }

    pub(super) fn responses(&self) -> Value {
        let input = self.input_total();
        json!({
            "input_tokens": input,
            "output_tokens": self.output,
            "total_tokens": input.saturating_add(self.output),
            "input_tokens_details": {"cached_tokens": self.read, "cache_write_tokens": self.creation},
        })
    }

    pub(super) fn observed(&self) -> bool {
        self.observed
    }
}
