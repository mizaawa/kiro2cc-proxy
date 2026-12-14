//! Kiro 上游调用公开入口：call_api / call_api_stream / call_mcp（含 MCP 重试）。
use super::errors::{ThrottleAction, UpstreamThrottled};
use super::retry::next_cred_attempt;
use std::collections::HashMap;
use tokio::time::sleep;

use super::core::{KiroProvider, MAX_RETRIES_PER_CREDENTIAL, MAX_TOTAL_RETRIES};

impl KiroProvider {
    pub async fn call_api(
        &self,
        request_body: &str,
        is_compact: bool,
        thinking_adaptive_requested: bool,
        bound_ids: &[u64],
    ) -> anyhow::Result<(reqwest::Response, u64, u64)> {
        self.call_api_with_retry(
            request_body,
            false,
            is_compact,
            thinking_adaptive_requested,
            bound_ids,
        )
        .await
    }

    /// 发送流式 API 请求
    ///
    /// 支持多账号故障转移：
    /// - 400 Bad Request: 直接返回错误，不计入账号失败（MONTHLY_REQUEST_COUNT 除外，见下条）
    /// - 401/403: 视为账号/权限问题，计入失败次数并允许故障转移
    /// - 402/400 MONTHLY_REQUEST_COUNT: 视为额度用尽，禁用账号并切换
    /// - 429/5xx/网络等瞬态错误: 在候选池内重试但不永久禁用（避免误把所有账号锁死）
    ///
    /// # Arguments
    /// * `request_body` - JSON 格式的请求体字符串
    /// * `is_compact` - 是否为 Claude Code `/compact` 压缩请求
    ///   （超时统一为 `UPSTREAM_TIMEOUT_SECS`，历史分档已移除）
    ///
    /// # Returns
    /// 返回原始的 HTTP Response，调用方负责处理流式数据
    pub async fn call_api_stream(
        &self,
        request_body: &str,
        is_compact: bool,
        thinking_adaptive_requested: bool,
        bound_ids: &[u64],
    ) -> anyhow::Result<(reqwest::Response, u64, u64)> {
        self.call_api_with_retry(
            request_body,
            true,
            is_compact,
            thinking_adaptive_requested,
            bound_ids,
        )
        .await
    }

    /// 发送 MCP API 请求
    ///
    /// 用于 WebSearch 等工具调用。MCP 调用不涉及 `/compact` 压缩语义，
    /// 与普通请求共用统一超时（`UPSTREAM_TIMEOUT_SECS`）。
    ///
    /// # Arguments
    /// * `request_body` - JSON 格式的 MCP 请求体字符串
    ///
    /// # Returns
    /// 返回原始的 HTTP Response
    pub async fn call_mcp(
        &self,
        request_body: &str,
        bound_ids: &[u64],
    ) -> anyhow::Result<(reqwest::Response, u64)> {
        self.call_mcp_with_retry(request_body, bound_ids).await
    }

    /// 内部方法：带重试逻辑的 MCP API 调用
    pub(crate) async fn call_mcp_with_retry(
        &self,
        request_body: &str,
        bound_ids: &[u64],
    ) -> anyhow::Result<(reqwest::Response, u64)> {
        let effective_pool = self.retry_pool_size(None, bound_ids);
        let max_retries = (effective_pool * MAX_RETRIES_PER_CREDENTIAL).min(MAX_TOTAL_RETRIES);
        let small_pool = effective_pool <= 1;
        let mut last_error: Option<anyhow::Error> = None;

        let continuation_id = Self::extract_continuation_id_from_request(request_body);
        // 本次请求内已限流的账号：重试时避开，但不销毁 sticky 绑定
        let mut throttled_in_request: Vec<u64> = Vec::new();

        let mut cred_attempts = HashMap::new();
        for attempt in 0..max_retries {
            let retry_scope = self.retry_scope(None, bound_ids, &cred_attempts);
            if retry_scope.as_ref().is_some_and(Vec::is_empty) {
                break;
            }
            let scope = retry_scope.as_deref().unwrap_or(bound_ids);
            // 获取调用上下文（MCP 不涉及模型选择，但同样应用 sticky 路由）
            let ctx = match self
                .token_manager
                .acquire_context_sticky(
                    None,
                    scope,
                    continuation_id.as_deref(),
                    &throttled_in_request,
                )
                .await
            {
                Ok(c) => c,
                Err(e) => {
                    // 候选账号全部处于账号级冷却：返回带 retry_after 的 429，而不是 502
                    if let Some(delay) = self.token_manager.pool_cooldown(None, bound_ids) {
                        return Err(UpstreamThrottled {
                            message: "429: all eligible accounts cooling down".into(),
                            retry_after: Some(delay),
                            account_level: true,
                        }
                        .into());
                    }
                    // 重试范围已收窄（部分账号已用尽单账号重试次数）：剩余候选不可用即结束，
                    // 保留此前更具体的上游错误
                    if retry_scope.is_some() {
                        if scope == bound_ids || last_error.is_none() {
                            last_error = Some(e);
                        }
                        break;
                    }
                    // 永久性选号失败（额度耗尽、手动禁用、refreshToken 撤销、模型不匹配）：重试无意义
                    if e.is::<crate::kiro::token_manager::PermanentSelectionError>() {
                        return Err(e);
                    }
                    last_error = Some(e);
                    continue;
                }
            };

            // RPM 硬限制：精确等待或多账号时 skip（先于并发 permit 获取，避免等待期间占用账号级并发槛位）
            let rpm_ok = self.wait_for_rpm_gate(ctx.id, " (mcp)").await;
            if !rpm_ok {
                tracing::info!(
                    "[RPM-GATE] credential={} RPM 满（MCP），跳过切换下一账号",
                    ctx.id
                );
                self.token_manager.report_throttled_for_rotation(ctx.id);
                if let Some(cid) = continuation_id.as_deref() {
                    self.token_manager.report_sticky_throttled(cid, ctx.id);
                }
                if !throttled_in_request.contains(&ctx.id) {
                    throttled_in_request.push(ctx.id);
                }
                let error = self.local_rpm_error(ctx.id);
                if small_pool {
                    return Err(error);
                }
                last_error = Some(error);
                continue;
            }

            // 获取全局与单账号并发 permit（退避 sleep 前均显式释放，防止占坑导致全站假死）；
            // 全局 permit 须为 Owned：成功时与单账号 permit 一起交给 hold_capacity 持有至响应体结束
            let _permit = self.concurrency_limit.clone().acquire_owned().await?;
            let _cred_permit = self.semaphore_for(ctx.id).acquire_owned().await?;
            if !self
                .token_manager
                .ready_to_send(ctx.id, ctx.identity_version)
            {
                continue;
            }
            let cred_attempt = next_cred_attempt(&mut cred_attempts, ctx.id);

            let url = self.mcp_url_for(&ctx.credentials);
            let headers = match self.build_mcp_headers(&ctx, cred_attempt) {
                Ok(h) => h,
                Err(e) => {
                    Self::avoid_on_retry(&mut throttled_in_request, ctx.id);
                    last_error = Some(e);
                    continue;
                }
            };

            // 发送请求（MCP 调用不涉及 /compact 压缩语义，固定使用普通超时）
            let client = match self.client_for(&ctx.credentials, false) {
                Ok(c) => c,
                Err(e) => {
                    Self::avoid_on_retry(&mut throttled_in_request, ctx.id);
                    last_error = Some(e);
                    continue;
                }
            };
            let effective_mcp_body = Self::rewrite_profile_arn(request_body, &ctx.credentials);
            if self.rpm_tracker.as_ref().is_some_and(|r| {
                !r.try_record_credential(ctx.id, self.token_manager.max_rpm_of(ctx.id).unwrap_or(0))
            }) {
                Self::avoid_on_retry(&mut throttled_in_request, ctx.id);
                let error = self.local_rpm_error(ctx.id);
                if small_pool {
                    return Err(error);
                }
                last_error = Some(error);
                continue;
            }
            let admission_limit = std::time::Duration::from_secs(180);
            let sending = async {
                let response = client
                    .post(&url)
                    .headers(headers)
                    .body(effective_mcp_body)
                    .send()
                    .await?;
                super::admission::admit_mcp(response).await
            };
            let result = tokio::time::timeout(admission_limit, sending)
                .await
                .map_err(|_| anyhow::anyhow!("Upstream timed out before admitting request"))
                .and_then(|r| r);
            let response = match result {
                Ok(resp) => resp,
                Err(e) => {
                    tracing::warn!(
                        "MCP 请求发送失败（尝试 {}/{}）: {}",
                        attempt + 1,
                        max_retries,
                        e
                    );
                    Self::avoid_on_retry(&mut throttled_in_request, ctx.id);
                    if !small_pool {
                        self.token_manager
                            .back_off_transport(ctx.id, ctx.identity_version);
                    }
                    last_error = Some(e);
                    if attempt + 1 < max_retries {
                        drop(_cred_permit);
                        drop(_permit);
                        sleep(Self::retry_delay(attempt)).await;
                    }
                    continue;
                }
            };

            let status = response.status();

            // 成功响应
            if status.is_success() {
                self.token_manager
                    .report_success(ctx.id, ctx.identity_version);
                self.token_manager
                    .sticky_succeeded(continuation_id.as_deref(), ctx.id);
                let response = super::admission::hold_capacity(response, _permit, _cred_permit);
                return Ok((response, ctx.id));
            }

            // 失败响应
            let failure_headers = response.headers().clone();
            let body = response.text().await.unwrap_or_default();

            // 402（IDE 形态）/ 400（cliProtocol 形态）额度用尽
            if Self::is_quota_exhausted_response(status.as_u16(), &body) {
                let has_available = self
                    .token_manager
                    .report_quota_for_identity(ctx.id, ctx.identity_version);
                if !has_available {
                    // 全局无可用账号：必须走 describe_unavailable 产出带
                    // QUOTA_EXHAUSTED_ALL_MARKER 的文案，否则这条错误串在
                    // handlers.rs 会被误判进 502 兜底，而非正确的 402。
                    anyhow::bail!(
                        "{}",
                        self.token_manager.describe_unavailable(None, bound_ids)
                    );
                }
                last_error = Some(anyhow::anyhow!("MCP 请求失败: {} {}", status, body));
                continue;
            }

            // 400 Bad Request - 请求问题，重试/切换账号无意义；
            // 例外：企业 IdC 账号缺失 profileArn 属确定性配置缺陷——首即禁用
            // （ProfileArnMissing，不做失败计数）并故障转移到其他账号
            if status.as_u16() == 400 {
                if Self::is_profile_arn_required_error(&body) {
                    tracing::warn!(
                        "MCP 请求失败（账号缺少 profileArn，尝试 {}/{}）: {} {}",
                        attempt + 1,
                        max_retries,
                        status,
                        body
                    );
                    // 确定性配置缺陷：首即禁用（ProfileArnMissing），不做失败计数
                    let has_available = self.token_manager.report_profile_arn_missing(ctx.id);
                    if let Some(ref store) = self.failure_log_store {
                        store.record(ctx.id, "mcp", status.as_u16(), &body);
                    }
                    if !has_available {
                        anyhow::bail!("MCP 请求失败（所有账号已用尽）: {} {}", status, body);
                    }
                    last_error = Some(anyhow::anyhow!("MCP 请求失败: {} {}", status, body));
                    continue;
                }
                anyhow::bail!("MCP 请求失败: {} {}", status, body);
            }

            // 401/403 账号问题
            if matches!(status.as_u16(), 401 | 403) {
                Self::avoid_on_retry(&mut throttled_in_request, ctx.id);
                let has_available = self.token_manager.report_failure(ctx.id);
                if let Some(ref store) = self.failure_log_store {
                    store.record(ctx.id, "mcp", status.as_u16(), &body);
                }
                if !has_available {
                    anyhow::bail!("MCP 请求失败（所有账号已用尽）: {} {}", status, body);
                }
                last_error = Some(anyhow::anyhow!("MCP 请求失败: {} {}", status, body));
                continue;
            }

            // 429 Too Many Requests - 限流：驱逐 sticky cache + rotation bias 轮转
            if status.as_u16() == 429 {
                let account_level = Self::is_account_rate_limited(&body);
                let retry_after = Self::upstream_retry_after(&failure_headers, &body);
                tracing::warn!(
                    "MCP 请求失败（上游限流，{}重试，尝试 {}/{}）: {} {}",
                    if small_pool {
                        "单账号延长间隔"
                    } else {
                        "切换账号"
                    },
                    attempt + 1,
                    max_retries,
                    status,
                    body
                );
                let action = self.account_backoff(
                    ctx.id,
                    ctx.identity_version,
                    small_pool,
                    account_level,
                    retry_after,
                    attempt,
                );
                self.token_manager.report_throttled(ctx.id);
                self.token_manager.report_throttled_for_rotation(ctx.id);
                if let Some(cid) = continuation_id.as_deref() {
                    self.token_manager.report_sticky_throttled(cid, ctx.id);
                }
                if !throttled_in_request.contains(&ctx.id) {
                    throttled_in_request.push(ctx.id);
                }
                if let Some(ref store) = self.throttle_log_store {
                    store.record(ctx.id, "mcp", status.as_u16(), &body, None);
                }
                last_error = Some(
                    UpstreamThrottled {
                        message: format!("MCP: {status} {body}"),
                        retry_after: retry_after.filter(|_| small_pool),
                        account_level,
                    }
                    .into(),
                );
                if attempt + 1 < max_retries {
                    match action {
                        ThrottleAction::Retry(delay) => {
                            drop(_cred_permit);
                            drop(_permit);
                            sleep(delay).await;
                        }
                        ThrottleAction::GiveUp => break,
                    }
                }
                continue;
            }

            // 408/5xx - 瞬态上游错误
            if status.as_u16() == 408 || status.is_server_error() {
                if !small_pool {
                    self.token_manager
                        .back_off_transport(ctx.id, ctx.identity_version);
                }
                Self::avoid_on_retry(&mut throttled_in_request, ctx.id);
                tracing::warn!(
                    "MCP 请求失败（上游瞬态错误，尝试 {}/{}）: {} {}",
                    attempt + 1,
                    max_retries,
                    status,
                    body
                );
                last_error = Some(anyhow::anyhow!("MCP 请求失败: {} {}", status, body));
                if attempt + 1 < max_retries {
                    drop(_cred_permit);
                    drop(_permit);
                    sleep(Self::retry_delay(attempt)).await;
                }
                continue;
            }

            // 其他 4xx
            if status.is_client_error() {
                anyhow::bail!("MCP 请求失败: {} {}", status, body);
            }

            // 兜底
            last_error = Some(anyhow::anyhow!("MCP 请求失败: {} {}", status, body));
            if attempt + 1 < max_retries {
                drop(_cred_permit);
                drop(_permit);
                sleep(Self::retry_delay(attempt)).await;
            }
        }

        Err(last_error.unwrap_or_else(|| {
            anyhow::anyhow!("MCP 请求失败：已达到最大重试次数（{}次）", max_retries)
        }))
    }
}
