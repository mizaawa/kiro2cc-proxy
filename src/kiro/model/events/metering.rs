// Copyright (c) 2026 Harllan He. Licensed under MIT.

//! Kiro 计量事件（MeteringEvent）模型：上游返回的真实 token 用量数据结构。
use serde::Deserialize;

use crate::kiro::parser::error::ParseResult;
use crate::kiro::parser::frame::Frame;

use super::base::EventPayload;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct MeteringEvent {
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub unit_plural: String,
    pub usage: f64,
    pub cache_read_input_tokens: Option<i32>,
    pub cache_creation_input_tokens: Option<i32>,
}

/// 桥接的一轮上游调用内：缓存计数是按字段覆盖的快照，不是增量；缺失不等于零。
#[derive(Default)]
pub(crate) struct MeteredCache {
    read: Option<i32>,
    creation: Option<i32>,
}

impl MeteredCache {
    pub(crate) fn update(&mut self, event: &MeteringEvent) {
        if let Some(n) = event.cache_read_input_tokens.filter(|n| *n >= 0) {
            self.read = Some(n);
        }
        if let Some(n) = event.cache_creation_input_tokens.filter(|n| *n >= 0) {
            self.creation = Some(n);
        }
    }

    pub(crate) fn pair(&self) -> Option<(i32, i32)> {
        self.read.zip(self.creation)
    }
}

impl EventPayload for MeteringEvent {
    fn from_frame(frame: &Frame) -> ParseResult<Self> {
        frame.payload_as_json()
    }
}
