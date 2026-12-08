// Copyright (c) 2026 Harllan He. Licensed under MIT.
//! 出站缓存模拟（Admin「缓存模拟」页，config `outboundCacheSimulation`）
//!
//! 开启后，所有协议（`/v1/messages`、`/cc/v1/messages`，以及经其转换的 OpenAI
//! `/v1/chat/completions`、`/v1/responses`）对客户端上报的 usage 缓存结构按本模块重写；
//! 本站点的用量落库（UsageTracker）仍使用重写前的原始值，不受影响。
//!
//! 同步零缓存开关独立于加权模拟：只在非流式响应中把全部输入计为普通输入。
//! 否则，开启模拟时每个请求按权重抽中一条规则，并在规则给出的范围内取一次读取 / 写入比例（[`OutboundCachePlan`]），
//! 同一请求的 message_start 与 message_delta 共用这份抽样结果，避免两处口径不一致。
//!
//! 换算（`C` = 原有链路得出的缓存总量 cache_read + cache_creation，`T` = 总输入）：
//! - 可分配缓存 `I = min(T, C × 膨胀%)`（规则未填膨胀时用全局膨胀，100 = 不膨胀）
//! - 缓存读取 `R = I × 读取%`
//! - 缓存写入 `W = (I − R) × 写入%`，对剩余可分配缓存应用相对写入比例
//! - 普通输入 `T − R − W`；先限制缓存总量再拆分，不挤占写入，总输入不变

use std::fmt;
use std::sync::LazyLock;

use parking_lot::RwLock;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::simulation::{PromptCacheUsage, split_creation_by_ephemeral_ratio};

/// 全局膨胀比例默认值（%），100 = 不膨胀
pub const DEFAULT_INFLATION_PERCENT: u32 = 100;
/// 膨胀比例上限（%）：超出总输入的部分会被截断，再大没有意义
pub const MAX_INFLATION_PERCENT: u32 = 10_000;
/// 单条规则权重上限
pub const MAX_WEIGHT: u32 = 1_000_000;
/// 规则条数上限
pub const MAX_RULES: usize = 100;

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
    /// 本条的膨胀比例（%）；None = 跟随全局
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

/// 出站缓存模拟配置（config.json `outboundCacheSimulation`）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundCacheConfig {
    /// 是否开启模拟缓存出站，默认 false
    #[serde(default)]
    pub enabled: bool,
    /// 非流式下游响应仅上报普通输入/输出；独立于 enabled，默认关闭
    #[serde(default)]
    pub zero_cache_on_non_stream: bool,
    /// 全局缓存膨胀比例（%），默认 100（不膨胀）
    #[serde(default = "default_inflation_percent")]
    pub inflation_percent: u32,
    /// 自定义缓存结构，至少一条
    #[serde(default = "default_rules")]
    pub rules: Vec<OutboundCacheRule>,
}

fn default_inflation_percent() -> u32 {
    DEFAULT_INFLATION_PERCENT
}

fn default_rules() -> Vec<OutboundCacheRule> {
    vec![OutboundCacheRule::default()]
}

impl Default for OutboundCacheConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            zero_cache_on_non_stream: false,
            inflation_percent: DEFAULT_INFLATION_PERCENT,
            rules: default_rules(),
        }
    }
}

impl OutboundCacheConfig {
    /// 校验取值范围，返回中文错误描述（Admin API 原样回给前端）
    pub fn validate(&self) -> Result<(), String> {
        if self.inflation_percent > MAX_INFLATION_PERCENT {
            return Err(format!("全局缓存膨胀比例不能超过 {MAX_INFLATION_PERCENT}%"));
        }
        if self.rules.is_empty() {
            return Err("自定义缓存结构至少保留一条".to_string());
        }
        if self.rules.len() > MAX_RULES {
            return Err(format!("自定义缓存结构最多 {MAX_RULES} 条"));
        }
        for (i, rule) in self.rules.iter().enumerate() {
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

    /// Snapshot the client's transport and settings together, before any upstream work.
    fn policy_for(&self, client_stream: bool) -> OutboundCachePolicy {
        if self.zero_cache_on_non_stream && !client_stream {
            OutboundCachePolicy::PlainInput
        } else if let Some(plan) = self.sample_plan() {
            OutboundCachePolicy::Simulate(plan)
        } else {
            OutboundCachePolicy::Passthrough
        }
    }

    /// 按权重抽一条规则并定下本次请求的比例；未开启或配置无效时返回 None（不改写）
    fn sample_plan(&self) -> Option<OutboundCachePlan> {
        if !self.enabled || self.rules.is_empty() {
            return None;
        }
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
            .unwrap_or((0, &self.rules[0]));
        Some(OutboundCachePlan {
            rule_index: index,
            inflation_percent: rule.inflation_percent.unwrap_or(self.inflation_percent),
            read_percent: rule.read_percent.sample(),
            write_percent: rule.write_percent.sample(),
        })
    }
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
    /// 把原有链路得出的缓存结构改写为出站结构，总输入保持不变
    ///
    /// `creation_1h_ratio` 为改写后 cache_creation 中 1h tier 的占比（沿用原结构的拆分比例）。
    pub fn apply(
        self,
        total_input: i32,
        cache_read: i32,
        cache_creation: i32,
        creation_1h_ratio: f64,
    ) -> PromptCacheUsage {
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
        let (creation_5m, creation_1h) =
            split_creation_by_ephemeral_ratio(write, creation_1h_ratio);
        PromptCacheUsage {
            input_tokens: input,
            cache_creation_input_tokens: write,
            cache_read_input_tokens: read,
            cache_creation_5m_input_tokens: creation_5m,
            cache_creation_1h_input_tokens: creation_1h,
        }
    }
}

/// 运行时生效的出站缓存模拟配置（main.rs 启动时注入，Admin API 热更新）
static OUTBOUND_CACHE: LazyLock<RwLock<OutboundCacheConfig>> =
    LazyLock::new(|| RwLock::new(OutboundCacheConfig::default()));

/// 替换运行时配置（调用方须先 `validate`）
pub fn set_outbound_cache_config(config: OutboundCacheConfig) {
    *OUTBOUND_CACHE.write() = config;
}

/// 读取运行时配置快照
pub fn outbound_cache_config() -> OutboundCacheConfig {
    OUTBOUND_CACHE.read().clone()
}

/// 为一个新请求确定出站策略；后续热切换不改变该请求的统计。
pub fn outbound_policy_for_request(client_stream: bool) -> OutboundCachePolicy {
    OUTBOUND_CACHE.read().policy_for(client_stream)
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
    fn default_config_matches_spec() {
        let cfg = OutboundCacheConfig::default();
        assert!(!cfg.enabled);
        assert!(!cfg.zero_cache_on_non_stream);
        assert_eq!(cfg.inflation_percent, 100);
        assert_eq!(cfg.rules, vec![rule("90", "60", None, 1)]);
        // 缺省字段反序列化同样落到默认值
        let parsed: OutboundCacheConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn config_json_shape_is_camel_case() {
        let cfg = OutboundCacheConfig {
            enabled: true,
            zero_cache_on_non_stream: true,
            inflation_percent: 120,
            rules: vec![rule("50-90", "60", Some(150), 3)],
        };
        let json = serde_json::to_value(&cfg).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "enabled": true,
                "zeroCacheOnNonStream": true,
                "inflationPercent": 120,
                "rules": [{
                    "readPercent": "50-90",
                    "writePercent": "60",
                    "inflationPercent": 150,
                    "weight": 3
                }]
            })
        );
    }

    #[test]
    fn validate_rejects_empty_rules_zero_weight_and_huge_inflation() {
        let mut cfg = OutboundCacheConfig::default();
        assert!(cfg.validate().is_ok());

        cfg.rules.clear();
        assert!(cfg.validate().is_err());

        cfg.rules = vec![rule("90", "60", None, 0)];
        assert!(cfg.validate().is_err());

        cfg.rules = vec![rule("90", "60", Some(MAX_INFLATION_PERCENT + 1), 1)];
        assert!(cfg.validate().is_err());

        cfg.rules = vec![rule("90", "60", None, 1)];
        cfg.inflation_percent = MAX_INFLATION_PERCENT + 1;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn apply_matches_documented_formula() {
        // 原始缓存 C = 1000，膨胀 100%：读 = 900，写 = (1000-900)*60% = 60
        let u = plan(100, 90, 60).apply(5000, 800, 200, 0.0);
        assert_eq!(u.cache_read_input_tokens, 900);
        assert_eq!(u.cache_creation_input_tokens, 60);
        assert_eq!(u.input_tokens, 5000 - 900 - 60);
        assert_eq!(u.total_input_tokens(), 5000);
        assert_eq!(u.cache_creation_5m_input_tokens, 60);
        assert_eq!(u.cache_creation_1h_input_tokens, 0);
    }

    #[test]
    fn apply_inflates_before_splitting() {
        // C = 1000，膨胀 150% → I = 1500：读 = 1350，写 = 150*60% = 90
        let u = plan(150, 90, 60).apply(10_000, 1000, 0, 0.0);
        assert_eq!(u.cache_read_input_tokens, 1350);
        assert_eq!(u.cache_creation_input_tokens, 90);
        assert_eq!(u.total_input_tokens(), 10_000);
    }

    #[test]
    fn saturated_budget_preserves_configured_writes() {
        // 现场配置：原始 10 万缓存，140% 膨胀。旧版先分给 read 会把写入挤成 0。
        let u = plan(140, 90, 97).apply(100_000, 95_000, 5_000, 0.25);
        assert_eq!(u.cache_read_input_tokens, 90_000);
        assert_eq!(u.cache_creation_input_tokens, 9_700);
        assert_eq!(u.input_tokens, 300);
        assert_eq!(
            (
                u.cache_creation_5m_input_tokens,
                u.cache_creation_1h_input_tokens
            ),
            (7_275, 2_425)
        );
        assert_eq!(u.total_input_tokens(), 100_000);
    }

    #[test]
    fn all_configured_percentages_obey_the_capped_budget() {
        // 覆盖权重表中的区间边界，不依赖随机抽中某条规则。
        for total in [0, 1, 99, 103_700, i32::MAX] {
            for inflation in [0, 100, 140, 150, 155, 165, MAX_INFLATION_PERCENT] {
                let budget = (i64::from(total) * i64::from(inflation) / 100).min(i64::from(total));
                for read in [0, 3, 5, 30, 65, 70, 75, 90, 99, 100] {
                    for write in [0, 97, 98, 99, 100] {
                        let u = plan(inflation, read, write).apply(total, total, 0, 0.5);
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
                        assert_eq!(
                            u.cache_creation_5m_input_tokens + u.cache_creation_1h_input_tokens,
                            u.cache_creation_input_tokens
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn apply_without_original_cache_reports_no_cache() {
        let u = plan(300, 90, 60).apply(800, 0, 0, 0.0);
        assert_eq!(u, PromptCacheUsage::uncached(800));
    }

    #[test]
    fn apply_keeps_1h_split_ratio() {
        let u = plan(100, 0, 100).apply(1000, 0, 400, 0.25);
        assert_eq!(u.cache_creation_input_tokens, 400);
        assert_eq!(u.cache_creation_1h_input_tokens, 100);
        assert_eq!(u.cache_creation_5m_input_tokens, 300);
    }

    #[test]
    fn sample_plan_disabled_returns_none() {
        assert!(OutboundCacheConfig::default().sample_plan().is_none());
    }

    #[test]
    fn nonstream_override_takes_priority_without_changing_streams() {
        for enabled in [false, true] {
            let mut cfg = OutboundCacheConfig {
                enabled,
                ..Default::default()
            };
            let original = cfg.policy_for(true);
            assert_eq!(
                matches!(original, OutboundCachePolicy::Simulate(_)),
                enabled
            );
            assert_eq!(cfg.policy_for(false), original);
            cfg.zero_cache_on_non_stream = true;
            assert_eq!(cfg.policy_for(false), OutboundCachePolicy::PlainInput);
            assert_eq!(cfg.policy_for(true), original);
        }
    }

    #[test]
    fn sample_plan_uses_rule_inflation_over_global() {
        let cfg = OutboundCacheConfig {
            enabled: true,
            zero_cache_on_non_stream: false,
            inflation_percent: 120,
            rules: vec![rule("80", "50", Some(200), 1)],
        };
        let p = cfg.sample_plan().unwrap();
        assert_eq!(p.inflation_percent, 200);
        assert_eq!((p.read_percent, p.write_percent), (80, 50));

        let cfg = OutboundCacheConfig {
            rules: vec![rule("80", "50", None, 1)],
            ..cfg
        };
        assert_eq!(cfg.sample_plan().unwrap().inflation_percent, 120);
    }

    #[test]
    fn sample_plan_follows_weights() {
        // 权重 3:1:2，规则 3 的概率应为 2/6
        let cfg = OutboundCacheConfig {
            enabled: true,
            zero_cache_on_non_stream: false,
            inflation_percent: 100,
            rules: vec![
                rule("10", "10", None, 3),
                rule("20", "20", None, 1),
                rule("30", "30", None, 2),
            ],
        };
        let n = 60_000;
        let mut hits = [0usize; 3];
        for _ in 0..n {
            hits[cfg.sample_plan().unwrap().rule_index] += 1;
        }
        let ratio = |i: usize| hits[i] as f64 / n as f64;
        assert!((ratio(0) - 0.5).abs() < 0.02, "{hits:?}");
        assert!((ratio(1) - 1.0 / 6.0).abs() < 0.02, "{hits:?}");
        assert!((ratio(2) - 1.0 / 3.0).abs() < 0.02, "{hits:?}");
    }
}
