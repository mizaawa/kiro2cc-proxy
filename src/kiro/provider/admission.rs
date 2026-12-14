//! An EventStream HTTP 200 can carry a rejection instead of a generation. Hold
//! only the prelude, up to the first content/tool event, then hand off the live
//! body. In particular, do not scan past content even if the next exception is
//! in the *same* HTTP chunk: after admission the round must never be replayed.
use super::KiroProvider;
use crate::kiro::model::events::Event;
use crate::kiro::parser::decoder::EventStreamDecoder;
use bytes::Bytes;
use futures::{StreamExt, stream};
use reqwest::{Body, Response, StatusCode};

impl KiroProvider {
    pub(crate) fn event_failure(event: &Event) -> Option<(StatusCode, &str)> {
        let (code, body) = match event {
            Event::Exception {
                exception_type,
                message,
            } if exception_type != "ContentLengthExceededException" => {
                (exception_type.as_str(), message.as_str())
            }
            Event::Error {
                error_code,
                error_message,
            } => (error_code.as_str(), error_message.as_str()),
            _ => return None,
        };
        let status = if Self::is_quota_exhausted_response(400, body) {
            StatusCode::PAYMENT_REQUIRED
        } else if Self::is_account_rate_limited(body)
            || matches!(code, "ThrottlingException" | "TooManyRequestsException")
        {
            StatusCode::TOO_MANY_REQUESTS
        } else if matches!(
            code,
            "InternalServerError"
                | "InternalServerException"
                | "ServiceUnavailableException"
                | "OverloadedException"
        ) {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::BAD_REQUEST
        };
        Some((status, body))
    }

    /// A failure after admission changes future routing, never the current round.
    pub(crate) fn observe_late_rejection(
        &self,
        id: u64,
        version: u64,
        status: StatusCode,
        body: &str,
    ) {
        if status == StatusCode::PAYMENT_REQUIRED {
            self.token_manager.report_quota_for_identity(id, version);
        } else if status == StatusCode::TOO_MANY_REQUESTS && Self::is_account_rate_limited(body) {
            let delay = Self::upstream_retry_after(&Default::default(), body)
                .unwrap_or_else(|| Self::account_throttle_delay(0));
            self.token_manager.cool_account(id, version, delay);
        }
    }
}

pub(super) async fn admit(mut response: Response) -> anyhow::Result<Response> {
    let mut decoder = EventStreamDecoder::new();
    let mut prefix = Vec::new();
    let mut metadata_bytes = 0;
    let mut context_full = false;
    'prelude: loop {
        let Some(chunk) = response.chunk().await? else {
            anyhow::ensure!(
                decoder.buffer_len() == 0 && context_full,
                "Upstream closed before generation started"
            );
            break;
        };
        metadata_bytes += chunk.len();
        // 整块原样留给下游重放（Bytes clone 只增引用计数）
        prefix.push(Ok::<Bytes, reqwest::Error>(chunk.clone()));
        // decode_chunk 惰性逐帧产出：首个正文帧即结束准入，其后的损坏帧交给下游流处理器报错，
        // 不能在这里提前解码整块，否则已有正文的请求会被误判为准入失败
        for frame in decoder.decode_chunk(&chunk) {
            let event = Event::from_frame(frame?)?;
            if let Some((status, body)) = KiroProvider::event_failure(&event) {
                let mut rejected = http::Response::new(Body::from(body.to_owned()));
                *rejected.status_mut() = status;
                *rejected.headers_mut() = response.headers().clone();
                rejected.headers_mut().remove(http::header::CONTENT_LENGTH);
                return Ok(Response::from(rejected));
            }
            match event {
                Event::AssistantResponse(a) if !a.content.is_empty() => break 'prelude,
                Event::ReasoningContent(r) if !r.text.is_empty() || !r.signature.is_empty() => {
                    break 'prelude;
                }
                Event::ToolUse(_) | Event::Exception { .. } => break 'prelude,
                Event::ContextUsage(c) => context_full |= c.context_usage_percentage >= 100.0,
                _ => (),
            }
        }
        anyhow::ensure!(
            metadata_bytes <= crate::kiro::parser::decoder::DEFAULT_MAX_BUFFER_SIZE,
            "Excessive EventStream prelude"
        );
    }
    let mut accepted = http::Response::new(());
    *accepted.status_mut() = response.status();
    *accepted.headers_mut() = response.headers().clone();
    let body = Body::wrap_stream(stream::iter(prefix).chain(response.bytes_stream()));
    Ok(Response::from(accepted.map(|_| body)))
}

/// reqwest::Response extensions would be dropped by bytes_stream(). Move both
/// permits into the actual body so cancellation or EOF releases them.
pub(super) fn hold_capacity(
    response: Response,
    global: tokio::sync::OwnedSemaphorePermit,
    credential: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    let mut head = http::Response::new(());
    *head.status_mut() = response.status();
    *head.headers_mut() = response.headers().clone();
    let stream = response.bytes_stream().map(move |chunk| {
        let _held = (&global, &credential);
        chunk
    });
    Response::from(head.map(|_| Body::wrap_stream(stream)))
}

/// JSON-RPC can also reject a request under HTTP 200. Only a structured error
/// is classified: successful search results may themselves quote quota codes.
pub(super) async fn admit_mcp(mut response: Response) -> anyhow::Result<Response> {
    if !response.status().is_success() {
        return Ok(response);
    }
    let mut head = http::Response::new(());
    *head.status_mut() = response.status();
    *head.headers_mut() = response.headers().clone();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len().saturating_add(chunk.len()) <= 16 * 1024 * 1024,
            "Excessive MCP response"
        );
        bytes.extend_from_slice(&chunk);
    }
    let envelope: serde_json::Value = serde_json::from_slice(&bytes)?;
    if let Some(err) = envelope.get("error").filter(|e| !e.is_null()) {
        let reason = err
            .get("data")
            .filter(|v| v.get("reason").is_some())
            .unwrap_or(err)
            .to_string();
        *head.status_mut() = if KiroProvider::is_quota_exhausted_response(400, &reason) {
            StatusCode::PAYMENT_REQUIRED
        } else if KiroProvider::is_account_rate_limited(&reason) {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::BAD_REQUEST
        };
        head.headers_mut().remove(http::header::CONTENT_LENGTH);
        return Ok(Response::from(head.map(|_| Body::from(reason))));
    }
    Ok(Response::from(head.map(|_| Body::from(bytes))))
}
