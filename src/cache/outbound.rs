// Copyright (c) 2026 Harllan He. Licensed under MIT.
//! 出站缓存模拟（Admin「缓存模拟」页，config `outboundCacheProfiles`）
//!
//! 管理员可以保存多份缓存配置，每个 API Key 选用其中一份（`ApiKey::cache_profile_id`）。
//! 未选用或选用的配置已不存在时透传原有链路的缓存统计。选用了配置的 Key 在所有协议
//! （`/v1/messages`、`/cc/v1/messages`，以及经其转换的 OpenAI `/v1/chat/completions`、
//! `/v1/responses`）上对客户端上报的 usage 缓存结构按配置重写；本站点的用量落库
//! （UsageTracker）仍使用重写前的原始值，不受影响。
//!
//! 配置内的「同步请求不计缓存」只作用于非流式响应：把全部输入计为普通输入。
//! 否则每个请求按权重抽中一条规则，并在规则给出的范围内取一次读取 / 写入比例（[`OutboundCachePlan`]），
//! 同一请求的 message_start 与 message_delta 共用这份抽样结果，避免两处口径不一致。
//!
//! 换算（`C` = 原有链路得出的缓存总量 cache_read + cache_creation，`T` = 总输入）：
//! - 可分配缓存 `I = min(T, C × 膨胀%)`（规则未填膨胀时用配置的膨胀，100 = 不膨胀）
//! - 缓存读取 `R = I × 读取%`
//! - 缓存写入 `W = (I − R) × 写入%`，全部按 1 小时 TTL 上报（`ephemeral_1h_input_tokens`）
//! - 普通输入 `T − R − W`；先限制缓存总量再拆分，不挤占写入，总输入不变

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::RwLock;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::simulation::PromptCacheUsage;

/// 膨胀比例默认值（%），100 = 不膨胀
pub const DEFAULT_INFLATION_PERCENT: u32 = 100;
/// 膨胀比例上限（%）：超出总输入的部分会被截断，再大没有意义
pub const MAX_INFLATION_PERCENT: u32 = 10_000;
/// 单条规则权重上限
pub const MAX_WEIGHT: u32 = 1_000_000;
/// 单份配置的规则条数上限
pub const MAX_RULES: usize = 100;
/// 缓存配置份数上限
pub const MAX_PROFILES: usize = 50;
/// 配置名称最大字符数
pub const MAX_PROFILE_NAME_CHARS: usize = 32;
/// 保留名称（不区分大小写）：API Key 的缓存策略里「透传」是固定选项
const RESERVED_PROFILE_NAMES: [&str; 2] = ["透传", "passthrough"];
/// 旧版全局配置迁移后的配置 ID（固定值，迁移中断后重跑仍指向同一份）
pub const LEGACY_PROFILE_ID: &str = "default";
/// 旧版全局配置迁移后的配置名称
pub const LEGACY_PROFILE_NAME: &str = "默认配置";

/// 百分比取值：固定值（`90`）或闭区间（`50-90`），取值 0~100
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PercentRange {
    pub min: u32,
    pub max: u32,
}

impl PercentRange {
    pub const fn fixed(v: u32) -> Self {
        Self { min: v, max: v }
    }

    /// 解析 `90` / `50-90`（允许两侧空白），返回中文错误描述
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("不能为空".to_string());
        }
        let parse_num = |part: &str| -> Result<u32, String> {
            let part = part.trim();
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("「{}」不是整数", raw.trim()));
            }
            part.parse::<u32>()
                .map_err(|_| format!("「{}」不是整数", raw.trim()))
        };
        let range = match s.split_once('-') {
            Some((a, b)) => Self {
                min: parse_num(a)?,
                max: parse_num(b)?,
            },
            None => Self::fixed(parse_num(s)?),
        };
        if range.max > 100 {
            return Err(format!("「{}」超过 100", raw.trim()));
        }
        if range.min > range.max {
            return Err(format!("「{}」范围下限大于上限", raw.trim()));
        }
        Ok(range)
    }

    /// 在闭区间内均匀取一个整数
    pub fn sample(self) -> u32 {
        if self.min >= self.max {
            self.min
        } else {
            fastrand::u32(self.min..=self.max)
        }
    }
}

impl fmt::Display for PercentRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.min == self.max {
            write!(f, "{}", self.min)
        } else {
            write!(f, "{}-{}", self.min, self.max)
        }
    }
}

impl Serialize for PercentRange {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for PercentRange {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // 兼容手写 config.json 时直接填数字
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Num(u64),
            Str(String),
        }
        let text = match Raw::deserialize(deserializer)? {
            Raw::Num(n) => n.to_string(),
            Raw::Str(s) => s,
        };
        PercentRange::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// 一条自定义缓存结构（按权重参与抽取）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundCacheRule {
    /// 缓存读取占膨胀后缓存的比例（%）
    pub read_percent: PercentRange,
    /// 剩余缓存中计为缓存写入的比例（%）
    pub write_percent: PercentRange,
    /// 本条的膨胀比例（%）；None = 跟随所在配置
    #[serde(default)]
    pub inflation_percent: Option<u32>,
    /// 权重（≥1）
    #[serde(default = "default_weight")]
    pub weight: u32,
}

fn default_weight() -> u32 {
    1
}

impl Default for OutboundCacheRule {
    fn default() -> Self {
        Self {
            read_percent: PercentRange::fixed(90),
            write_percent: PercentRange::fixed(60),
            inflation_percent: None,
            weight: 1,
        }
    }
}

fn default_inflation_percent() -> u32 {
    DEFAULT_INFLATION_PERCENT
}

fn default_rules() -> Vec<OutboundCacheRule> {
    vec![OutboundCacheRule::default()]
}

fn default_simulate_cache() -> bool {
    true
}

/// 缓存配置的可编辑内容（Admin 新建 / 修改请求体，不含 ID）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundCacheProfileInput {
    /// 配置名称（展示在 API Key 的缓存策略选项上）
    pub name: String,
    /// 非流式下游响应仅上报普通输入/输出，创建时默认关闭，更新时缺省保留原值
    #[serde(default)]
    pub zero_cache_on_non_stream: Option<bool>,
    /// 是否用加权规则改写未被同步零缓存覆盖的请求；创建时默认 true，更新时缺省保留原值。
    #[serde(default)]
    pub simulate_cache: Option<bool>,
    /// 配置的缓存膨胀比例（%），默认 100（不膨胀）
    #[serde(default = "default_inflation_percent")]
    pub inflation_percent: u32,
    /// 自定义缓存结构，至少一条
    #[serde(default = "default_rules")]
    pub rules: Vec<OutboundCacheRule>,
}

/// 一份已保存的缓存配置（config.json `outboundCacheProfiles` 的元素）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundCacheProfile {
    /// 服务端生成的稳定 ID，API Key 以此引用
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub zero_cache_on_non_stream: bool,
    /// 是否用加权规则改写未被同步零缓存覆盖的请求；旧版配置缺省为 true。
    #[serde(default = "default_simulate_cache")]
    pub simulate_cache: bool,
    #[serde(default = "default_inflation_percent")]
    pub inflation_percent: u32,
    #[serde(default = "default_rules")]
    pub rules: Vec<OutboundCacheRule>,
}

/// 生成新的配置 ID
pub fn new_profile_id() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("cp-{}", &id[..12])
}

/// 校验配置名称（调用方已去除首尾空白）
fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("配置名称不能为空".to_string());
    }
    if name.chars().count() > MAX_PROFILE_NAME_CHARS {
        return Err(format!("配置名称不能超过 {MAX_PROFILE_NAME_CHARS} 个字符"));
    }
    if name.chars().any(char::is_control) {
        return Err("配置名称不能包含控制字符".to_string());
    }
    let lower = name.to_lowercase();
    if RESERVED_PROFILE_NAMES.iter().any(|r| *r == lower) {
        return Err(format!("「{name}」是保留名称，请换一个"));
    }
    Ok(())
}

/// 校验膨胀比例与规则表，返回中文错误描述（Admin API 原样回给前端）
fn validate_structure(inflation_percent: u32, rules: &[OutboundCacheRule]) -> Result<(), String> {
    if inflation_percent > MAX_INFLATION_PERCENT {
        return Err(format!("缓存膨胀比例不能超过 {MAX_INFLATION_PERCENT}%"));
    }
    if rules.is_empty() {
        return Err("自定义缓存结构至少保留一条".to_string());
    }
    if rules.len() > MAX_RULES {
        return Err(format!("自定义缓存结构最多 {MAX_RULES} 条"));
    }
    for (i, rule) in rules.iter().enumerate() {
        let no = i + 1;
        for (name, range) in [
            ("缓存读取", rule.read_percent),
            ("相对缓存写入", rule.write_percent),
        ] {
            if range.max > 100 || range.min > range.max {
                return Err(format!("第 {no} 条{name}取值无效：{range}"));
            }
        }
        if let Some(v) = rule.inflation_percent
            && v > MAX_INFLATION_PERCENT
        {
            return Err(format!(
                "第 {no} 条缓存膨胀不能超过 {MAX_INFLATION_PERCENT}%"
            ));
        }
        if rule.weight == 0 || rule.weight > MAX_WEIGHT {
            return Err(format!("第 {no} 条权重须在 1~{MAX_WEIGHT} 之间"));
        }
    }
    Ok(())
}

/// 规则按「读取区间、写入区间、生效膨胀、权重」排序后的结构指纹。
/// 生效膨胀已折算配置膨胀，所以「规则留空 + 配置 120」与「规则填 120」视为相同。
type RuleKey = (u32, u32, u32, u32, u32, u32);

fn structure_key(inflation_percent: u32, rules: &[OutboundCacheRule]) -> Vec<RuleKey> {
    let mut keys: Vec<RuleKey> = rules
        .iter()
        .map(|r| {
            (
                r.read_percent.min,
                r.read_percent.max,
                r.write_percent.min,
                r.write_percent.max,
                r.inflation_percent.unwrap_or(inflation_percent),
                r.weight,
            )
        })
        .collect();
    keys.sort_unstable();
    keys
}

impl OutboundCacheProfileInput {
    /// 去除名称首尾空白
    pub fn normalized(mut self) -> Self {
        self.name = self.name.trim().to_string();
        self
    }

    /// 校验取值范围（名称、膨胀、规则），不检查与其他配置是否重复
    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        validate_structure(self.inflation_percent, &self.rules)
    }

    pub fn into_profile(
        self,
        id: String,
        previous: Option<&OutboundCacheProfile>,
    ) -> OutboundCacheProfile {
        OutboundCacheProfile {
            id,
            name: self.name,
            simulate_cache: self
                .simulate_cache
                .unwrap_or_else(|| previous.is_none_or(|p| p.simulate_cache)),
            zero_cache_on_non_stream: self
                .zero_cache_on_non_stream
                .unwrap_or_else(|| previous.is_some_and(|p| p.zero_cache_on_non_stream)),
            inflation_percent: self.inflation_percent,
            rules: self.rules,
        }
    }
}

impl OutboundCacheProfile {
    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("配置 ID 不能为空".to_string());
        }
        validate_name(&self.name)?;
        validate_structure(self.inflation_percent, &self.rules)
            .map_err(|e| format!("「{}」{}", self.name, e))
    }

    /// 两份配置的缓存结构是否相同（与名称、规则顺序无关）
    pub fn same_structure(&self, other: &Self) -> bool {
        self.simulate_cache == other.simulate_cache
            && self.zero_cache_on_non_stream == other.zero_cache_on_non_stream
            && structure_key(self.inflation_percent, &self.rules)
                == structure_key(other.inflation_percent, &other.rules)
    }

    /// Snapshot the client's transport and settings together, before any upstream work.
    fn policy_for(&self, client_stream: bool) -> OutboundCachePolicy {
        if self.zero_cache_on_non_stream && !client_stream {
            OutboundCachePolicy::PlainInput
        } else if self.simulate_cache {
            OutboundCachePolicy::Simulate(self.sample_plan())
        } else {
            OutboundCachePolicy::Passthrough
        }
    }

    /// 按权重抽一条规则并定下本次请求的比例
    fn sample_plan(&self) -> OutboundCachePlan {
        let Some(first) = self.rules.first() else {
            // validate 保证至少一条；兜底按不膨胀、全读处理不会发生
            return OutboundCachePlan {
                rule_index: 0,
                inflation_percent: self.inflation_percent,
                read_percent: 0,
                write_percent: 0,
            };
        };
        let total: u64 = self.rules.iter().map(|r| u64::from(r.weight.max(1))).sum();
        let mut pick = fastrand::u64(0..total);
        let (index, rule) = self
            .rules
            .iter()
            .enumerate()
            .find(|(_, r)| {
                let w = u64::from(r.weight.max(1));
                if pick < w {
                    true
                } else {
                    pick -= w;
                    false
                }
            })
            .unwrap_or((0, first));
        OutboundCachePlan {
            rule_index: index,
            inflation_percent: rule.inflation_percent.unwrap_or(self.inflation_percent),
            read_percent: rule.read_percent.sample(),
            write_percent: rule.write_percent.sample(),
        }
    }
}

/// 校验整组配置：单份合法、ID 不重复、名称不重复（不区分大小写）、缓存结构不重复
pub fn validate_profiles(profiles: &[OutboundCacheProfile]) -> Result<(), String> {
    if profiles.len() > MAX_PROFILES {
        return Err(format!("缓存配置最多 {MAX_PROFILES} 份"));
    }
    let mut ids = HashSet::new();
    let mut names: HashMap<String, &str> = HashMap::new();
    for (i, p) in profiles.iter().enumerate() {
        p.validate()?;
        if !ids.insert(p.id.as_str()) {
            return Err(format!("配置 ID 重复：{}", p.id));
        }
        if let Some(prev) = names.insert(p.name.to_lowercase(), p.name.as_str()) {
            return Err(format!("配置名称「{}」与「{}」重复", p.name, prev));
        }
        if let Some(prev) = profiles[..i].iter().find(|q| q.same_structure(p)) {
            return Err(format!(
                "「{}」与「{}」的缓存结构完全相同，请调整后再保存",
                p.name, prev.name
            ));
        }
    }
    Ok(())
}

/// Per-request policy for client-visible usage only; never used for cache commits or billing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundCachePolicy {
    Passthrough,
    PlainInput,
    Simulate(OutboundCachePlan),
}

/// 单个请求抽中的出站缓存方案（比例已在范围内取定）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboundCachePlan {
    /// 抽中规则的下标（日志用）
    pub rule_index: usize,
    pub inflation_percent: u32,
    pub read_percent: u32,
    pub write_percent: u32,
}

impl OutboundCachePlan {
    /// 把原有链路得出的缓存结构改写为出站结构，总输入保持不变。
    /// 模拟出的缓存写入全部按 1 小时 TTL 上报。
    pub fn apply(self, total_input: i32, cache_read: i32, cache_creation: i32) -> PromptCacheUsage {
        let total = i64::from(total_input.max(0));
        let original = i64::from(cache_read.max(0)) + i64::from(cache_creation.max(0));
        // 先限制可分配的缓存，再在同一基数上拆读写。先保读再截写会把 90/97 报成 100/0。
        let inflated = (original * i64::from(self.inflation_percent.min(MAX_INFLATION_PERCENT))
            / 100)
            .min(total);
        let read = inflated * i64::from(self.read_percent.min(100)) / 100;
        let write = (inflated - read) * i64::from(self.write_percent.min(100)) / 100;
        let input = total - read - write;
        // total ≤ i32::MAX，三者均落在 [0, total]，转换不会溢出
        let (read, write, input) = (read as i32, write as i32, input as i32);
        PromptCacheUsage {
            input_tokens: input,
            cache_creation_input_tokens: write,
            cache_read_input_tokens: read,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: write,
        }
    }
}

/// 运行时生效的缓存配置列表（main.rs 启动时注入，Admin API 热更新）
static OUTBOUND_PROFILES: LazyLock<RwLock<Vec<OutboundCacheProfile>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));

// Explicit server-wide override; never infer it from an individual profile.
static ZERO_CACHE_ON_NON_STREAM: AtomicBool = AtomicBool::new(false);

pub fn global_sync_zero() -> bool {
    ZERO_CACHE_ON_NON_STREAM.load(Ordering::Acquire)
}

pub fn set_global_sync_zero(enabled: bool) {
    ZERO_CACHE_ON_NON_STREAM.store(enabled, Ordering::Release);
}

/// 替换运行时配置列表（调用方须先 `validate_profiles`）
pub fn set_outbound_cache_profiles(profiles: Vec<OutboundCacheProfile>) {
    *OUTBOUND_PROFILES.write() = profiles;
}

/// 读取运行时配置列表快照
pub fn outbound_cache_profiles() -> Vec<OutboundCacheProfile> {
    OUTBOUND_PROFILES.read().clone()
}

/// 为一个新请求确定出站策略；后续热切换不改变该请求的统计。
/// `profile_id` 为 None（透传）或指向已删除的配置时原样上报。
pub fn outbound_policy_for_request(
    profile_id: Option<&str>,
    client_stream: bool,
) -> OutboundCachePolicy {
    if !client_stream && global_sync_zero() {
        return OutboundCachePolicy::PlainInput;
    }
    policy_in(&OUTBOUND_PROFILES.read(), profile_id, client_stream)
}

fn policy_in(
    profiles: &[OutboundCacheProfile],
    profile_id: Option<&str>,
    client_stream: bool,
) -> OutboundCachePolicy {
    let Some(id) = profile_id else {
        return OutboundCachePolicy::Passthrough;
    };
    profiles
        .iter()
        .find(|p| p.id == id)
        .map_or(OutboundCachePolicy::Passthrough, |p| {
            p.policy_for(client_stream)
        })
}

/// 启动时载入：去掉不合法、ID / 名称 / 结构重复的配置（按出现顺序保留第一份），返回警告文案
pub fn sanitize_profiles(
    profiles: Vec<OutboundCacheProfile>,
) -> (Vec<OutboundCacheProfile>, Vec<String>) {
    let mut kept: Vec<OutboundCacheProfile> = Vec::new();
    let mut warnings = Vec::new();
    for p in profiles {
        if kept.len() >= MAX_PROFILES {
            warnings.push(format!(
                "缓存配置超过 {MAX_PROFILES} 份，已忽略「{}」",
                p.name
            ));
            continue;
        }
        let mut candidate = kept.clone();
        candidate.push(p.clone());
        match validate_profiles(&candidate) {
            Ok(()) => kept.push(p),
            Err(e) => warnings.push(format!("已忽略缓存配置「{}」：{}", p.name, e)),
        }
    }
    (kept, warnings)
}

/// 旧版（≤ 3.6.13）全局出站缓存配置，只用于一次性迁移
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyOutboundCacheConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub zero_cache_on_non_stream: bool,
    #[serde(default = "default_inflation_percent")]
    pub inflation_percent: u32,
    #[serde(default = "default_rules")]
    pub rules: Vec<OutboundCacheRule>,
}

impl LegacyOutboundCacheConfig {
    /// 把旧版配置转换成一份缓存配置。
    /// 只开启同步零缓存时保留流式透传；两个开关都关闭时不绑定已有 Key，保留可选的规则配置。
    pub fn to_profile(&self) -> OutboundCacheProfile {
        OutboundCacheProfile {
            id: LEGACY_PROFILE_ID.to_string(),
            name: LEGACY_PROFILE_NAME.to_string(),
            simulate_cache: self.enabled || !self.zero_cache_on_non_stream,
            zero_cache_on_non_stream: self.zero_cache_on_non_stream,
            inflation_percent: self.inflation_percent,
            rules: self.rules.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(inflation: u32, read: u32, write: u32) -> OutboundCachePlan {
        OutboundCachePlan {
            rule_index: 0,
            inflation_percent: inflation,
            read_percent: read,
            write_percent: write,
        }
    }

    fn rule(read: &str, write: &str, inflation: Option<u32>, weight: u32) -> OutboundCacheRule {
        OutboundCacheRule {
            read_percent: PercentRange::parse(read).unwrap(),
            write_percent: PercentRange::parse(write).unwrap(),
            inflation_percent: inflation,
            weight,
        }
    }

    fn profile(
        id: &str,
        name: &str,
        inflation: u32,
        rules: Vec<OutboundCacheRule>,
    ) -> OutboundCacheProfile {
        OutboundCacheProfile {
            id: id.to_string(),
            name: name.to_string(),
            simulate_cache: true,
            zero_cache_on_non_stream: false,
            inflation_percent: inflation,
            rules,
        }
    }

    #[test]
    fn percent_range_parses_fixed_and_range() {
        assert_eq!(PercentRange::parse("90"), Ok(PercentRange::fixed(90)));
        assert_eq!(
            PercentRange::parse(" 50 - 90 "),
            Ok(PercentRange { min: 50, max: 90 })
        );
        assert_eq!(PercentRange::parse("0"), Ok(PercentRange::fixed(0)));
        assert_eq!(PercentRange::parse("100"), Ok(PercentRange::fixed(100)));
    }

    #[test]
    fn percent_range_rejects_invalid_input() {
        for bad in [
            "", "101", "90-50", "-5", "5-", "a", "1.5", "50-101", "1-2-3",
        ] {
            assert!(PercentRange::parse(bad).is_err(), "应拒绝: {bad:?}");
        }
    }

    #[test]
    fn percent_range_sample_stays_in_bounds() {
        let r = PercentRange { min: 50, max: 90 };
        for _ in 0..500 {
            let v = r.sample();
            assert!((50..=90).contains(&v), "{v}");
        }
        assert_eq!(PercentRange::fixed(42).sample(), 42);
    }

    #[test]
    fn percent_range_serde_roundtrip_and_numeric_input() {
        let r = PercentRange { min: 50, max: 90 };
        assert_eq!(serde_json::to_string(&r).unwrap(), "\"50-90\"");
        let back: PercentRange = serde_json::from_str("\"50-90\"").unwrap();
        assert_eq!(back, r);
        let num: PercentRange = serde_json::from_str("90").unwrap();
        assert_eq!(num, PercentRange::fixed(90));
        assert!(serde_json::from_str::<PercentRange>("\"120\"").is_err());
    }

    #[test]
    fn profile_input_defaults_and_json_shape() {
        let input: OutboundCacheProfileInput =
            serde_json::from_str(r#"{"name":"  稳定命中  "}"#).unwrap();
        let input = input.normalized();
        assert_eq!(input.name, "稳定命中");
        assert_eq!(input.zero_cache_on_non_stream, None);
        assert_eq!(input.simulate_cache, None);
        assert_eq!(input.inflation_percent, 100);
        assert_eq!(input.rules, vec![rule("90", "60", None, 1)]);
        assert!(input.validate().is_ok());

        let p = OutboundCacheProfileInput {
            name: "A".into(),
            simulate_cache: Some(true),
            zero_cache_on_non_stream: Some(true),
            inflation_percent: 120,
            rules: vec![rule("50-90", "60", Some(150), 3)],
        }
        .into_profile("cp-1".into(), None);
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({
                "id": "cp-1",
                "name": "A",
                "simulateCache": true,
                "zeroCacheOnNonStream": true,
                "inflationPercent": 120,
                "rules": [{"readPercent": "50-90", "writePercent": "60", "inflationPercent": 150, "weight": 3}]
            })
        );
    }

    #[test]
    fn profile_validation_rejects_bad_names_and_values() {
        let ok = profile("a", "A", 100, vec![rule("90", "60", None, 1)]);
        assert!(ok.validate().is_ok());
        let long = "长".repeat(MAX_PROFILE_NAME_CHARS + 1);
        for name in ["", "透传", "Passthrough", "a\nb", long.as_str()] {
            assert!(
                profile("a", name, 100, ok.rules.clone())
                    .validate()
                    .is_err(),
                "{name:?}"
            );
        }
        assert!(profile("a", "A", 100, vec![]).validate().is_err());
        assert!(
            profile("a", "A", 100, vec![rule("90", "60", None, 0)])
                .validate()
                .is_err()
        );
        assert!(
            profile("a", "A", MAX_INFLATION_PERCENT + 1, ok.rules.clone())
                .validate()
                .is_err()
        );
        assert!(
            profile(
                "a",
                "A",
                100,
                vec![rule("90", "60", Some(MAX_INFLATION_PERCENT + 1), 1)]
            )
            .validate()
            .is_err()
        );
        assert!(profile(" ", "A", 100, ok.rules).validate().is_err());
    }

    #[test]
    fn profiles_must_not_repeat_id_name_or_structure() {
        let a = profile(
            "a",
            "Alpha",
            100,
            vec![rule("90", "60", None, 1), rule("10", "0", None, 2)],
        );
        let b = profile("b", "Beta", 100, vec![rule("80", "60", None, 1)]);
        assert!(validate_profiles(&[a.clone(), b.clone()]).is_ok());

        let same_id = OutboundCacheProfile {
            name: "Gamma".into(),
            ..b.clone()
        };
        let same_id = OutboundCacheProfile {
            id: "a".into(),
            ..same_id
        };
        assert!(
            validate_profiles(&[a.clone(), same_id])
                .unwrap_err()
                .contains("ID")
        );

        let same_name = OutboundCacheProfile {
            name: "ALPHA".into(),
            ..b.clone()
        };
        assert!(
            validate_profiles(&[a.clone(), same_name])
                .unwrap_err()
                .contains("名称")
        );

        // 规则换了顺序、膨胀从规则移到配置上，结构仍然相同
        let reordered = profile(
            "c",
            "Gamma",
            100,
            vec![rule("10", "0", Some(100), 2), rule("90", "60", None, 1)],
        );
        assert!(
            validate_profiles(&[a.clone(), reordered.clone()])
                .unwrap_err()
                .contains("结构")
        );
        // 同步零缓存开关不同即视为不同配置
        let zero = OutboundCacheProfile {
            zero_cache_on_non_stream: true,
            ..reordered
        };
        assert!(validate_profiles(&[a, zero]).is_ok());
    }

    #[test]
    fn sanitize_keeps_first_valid_profile() {
        let a = profile("a", "Alpha", 100, vec![rule("90", "60", None, 1)]);
        let dup = profile("b", "Beta", 100, vec![rule("90", "60", None, 1)]);
        let bad = profile("c", "Gamma", 100, vec![rule("90", "60", None, 0)]);
        let ok = profile("d", "Delta", 120, vec![rule("90", "60", None, 1)]);
        let (kept, warnings) = sanitize_profiles(vec![a, dup, bad, ok]);
        assert_eq!(
            kept.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["a", "d"]
        );
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn apply_matches_documented_formula_and_reports_1h_writes() {
        // 原始缓存 C = 1000，膨胀 100%：读 = 900，写 = (1000-900)*60% = 60
        let u = plan(100, 90, 60).apply(5000, 800, 200);
        assert_eq!(u.cache_read_input_tokens, 900);
        assert_eq!(u.cache_creation_input_tokens, 60);
        assert_eq!(u.input_tokens, 5000 - 900 - 60);
        assert_eq!(u.total_input_tokens(), 5000);
        assert_eq!(u.cache_creation_5m_input_tokens, 0);
        assert_eq!(u.cache_creation_1h_input_tokens, 60);
    }

    #[test]
    fn apply_inflates_before_splitting() {
        // C = 1000，膨胀 150% → I = 1500：读 = 1350，写 = 150*60% = 90
        let u = plan(150, 90, 60).apply(10_000, 1000, 0);
        assert_eq!(u.cache_read_input_tokens, 1350);
        assert_eq!(u.cache_creation_input_tokens, 90);
        assert_eq!(u.cache_creation_1h_input_tokens, 90);
        assert_eq!(u.total_input_tokens(), 10_000);
    }

    #[test]
    fn saturated_budget_preserves_configured_writes() {
        // 原始 10 万缓存，140% 膨胀。先分给 read 会把写入挤成 0。
        let u = plan(140, 90, 97).apply(100_000, 95_000, 5_000);
        assert_eq!(u.cache_read_input_tokens, 90_000);
        assert_eq!(u.cache_creation_input_tokens, 9_700);
        assert_eq!(u.input_tokens, 300);
        assert_eq!(
            (
                u.cache_creation_5m_input_tokens,
                u.cache_creation_1h_input_tokens
            ),
            (0, 9_700)
        );
        assert_eq!(u.total_input_tokens(), 100_000);
    }

    #[test]
    fn all_configured_percentages_obey_the_capped_budget() {
        for total in [0, 1, 99, 103_700, i32::MAX] {
            for inflation in [0, 100, 140, 150, 155, 165, MAX_INFLATION_PERCENT] {
                let budget = (i64::from(total) * i64::from(inflation) / 100).min(i64::from(total));
                for read in [0, 3, 5, 30, 65, 70, 75, 90, 99, 100] {
                    for write in [0, 97, 98, 99, 100] {
                        let u = plan(inflation, read, write).apply(total, total, 0);
                        let r = budget * i64::from(read) / 100;
                        let w = (budget - r) * i64::from(write) / 100;
                        assert_eq!(
                            (
                                i64::from(u.cache_read_input_tokens),
                                i64::from(u.cache_creation_input_tokens)
                            ),
                            (r, w)
                        );
                        assert_eq!(u.total_input_tokens(), total);
                        assert_eq!(u.cache_creation_5m_input_tokens, 0);
                        assert_eq!(
                            u.cache_creation_1h_input_tokens,
                            u.cache_creation_input_tokens
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn apply_without_original_cache_reports_no_cache() {
        let u = plan(300, 90, 60).apply(800, 0, 0);
        assert_eq!(u, PromptCacheUsage::uncached(800));
    }

    #[test]
    fn policy_depends_on_key_profile_and_transport() {
        let a = profile("a", "Alpha", 120, vec![rule("80", "50", Some(200), 1)]);
        let zero = OutboundCacheProfile {
            id: "z".into(),
            name: "Zero".into(),
            zero_cache_on_non_stream: true,
            ..profile("z", "Zero", 100, vec![rule("70", "40", None, 1)])
        };
        let p = a.policy_for(true);
        assert_eq!(p, OutboundCachePolicy::Simulate(plan(200, 80, 50)));
        assert_eq!(a.policy_for(false), p);
        assert_eq!(zero.policy_for(false), OutboundCachePolicy::PlainInput);
        assert_eq!(
            zero.policy_for(true),
            OutboundCachePolicy::Simulate(plan(100, 70, 40))
        );

        // 透传、未知 ID 均原样上报（不碰进程级运行时列表，避免与其他用例并发干扰）
        let profiles = [a, zero];
        for stream in [false, true] {
            assert_eq!(
                policy_in(&profiles, None, stream),
                OutboundCachePolicy::Passthrough
            );
            assert_eq!(
                policy_in(&profiles, Some("deleted"), stream),
                OutboundCachePolicy::Passthrough
            );
            assert!(matches!(
                policy_in(&profiles, Some("a"), stream),
                OutboundCachePolicy::Simulate(_)
            ));
        }
        assert_eq!(
            policy_in(&profiles, Some("z"), false),
            OutboundCachePolicy::PlainInput
        );
    }

    #[test]
    fn sample_plan_uses_rule_inflation_over_profile() {
        let p = profile("a", "A", 120, vec![rule("80", "50", None, 1)]);
        assert_eq!(p.sample_plan().inflation_percent, 120);
        let p = profile("a", "A", 120, vec![rule("80", "50", Some(200), 1)]);
        assert_eq!(p.sample_plan().inflation_percent, 200);
    }

    #[test]
    fn sample_plan_follows_weights() {
        // 权重 3:1:2，规则 3 的概率应为 2/6
        let p = profile(
            "a",
            "A",
            100,
            vec![
                rule("10", "10", None, 3),
                rule("20", "20", None, 1),
                rule("30", "30", None, 2),
            ],
        );
        let n = 60_000;
        let mut hits = [0usize; 3];
        for _ in 0..n {
            hits[p.sample_plan().rule_index] += 1;
        }
        let ratio = |i: usize| hits[i] as f64 / n as f64;
        assert!((ratio(0) - 0.5).abs() < 0.02, "{hits:?}");
        assert!((ratio(1) - 1.0 / 6.0).abs() < 0.02, "{hits:?}");
        assert!((ratio(2) - 1.0 / 3.0).abs() < 0.02, "{hits:?}");
    }

    #[test]
    fn legacy_config_converts_to_fixed_profile() {
        let legacy: LegacyOutboundCacheConfig = serde_json::from_str(
            r#"{"enabled": true, "inflationPercent": 130,
                "rules": [{"readPercent": "50-90", "writePercent": 60, "weight": 2}]}"#,
        )
        .unwrap();
        assert!(legacy.enabled);
        let p = legacy.to_profile();
        assert_eq!(p.id, LEGACY_PROFILE_ID);
        assert_eq!(p.name, LEGACY_PROFILE_NAME);
        assert_eq!(p.inflation_percent, 130);
        assert_eq!(p.rules, vec![rule("50-90", "60", None, 2)]);
        assert!(p.validate().is_ok());

        let off: LegacyOutboundCacheConfig = serde_json::from_str("{}").unwrap();
        assert!(!off.enabled);
        assert_eq!(off.to_profile().rules, vec![rule("90", "60", None, 1)]);
    }
}
