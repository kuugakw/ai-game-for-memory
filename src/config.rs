//! 配置项。

use std::path::PathBuf;

use crate::error::{MemoryError, Result};

/// 记忆引擎配置。
///
/// 用 `Config::new(workspace)` 取得默认值，再通过 `with_*` 方法覆盖需要的字段。
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// 数据目录（workspace）根路径。
    pub workspace: PathBuf,
    /// 上下文窗口的估算 token 上限。
    pub context_max_tokens: usize,
    /// 超过上限时一次淘汰最旧内容的比例，取值 `(0, 1]`。
    pub context_eviction_ratio: f64,
    /// 临时流水按几小时滚动一次，取值 `1..=24`。
    pub staging_roll_hours: u32,
    /// 知识检索默认返回条数。
    pub rag_top_k: usize,
    /// 是否仅对高风险决策启动正反合审查（中风险在 `false` 时才审查）。
    pub review_high_risk_only: bool,
    /// 清除上下文前是否自动创建快照。
    pub snapshot_on_context_clear: bool,
    /// 临时流水文件保留天数；超过后可被 `full_cleanup` 清理。
    pub retention_days: u32,
    /// 知识冲突检测的 Jaccard 相似度阈值，取值 `[0, 1]`；`0` 表示关闭相似文本拦截。
    pub conflict_threshold: f64,
    /// hybrid 检索中向量通道在 RRF 融合里的权重（BM25 通道固定为 1.0）。
    pub hybrid_vector_weight: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            workspace: PathBuf::from("ai_game_for_memory_data"),
            // 与 dsh-ai-for-memory 的绝对输入预算保持一致：大模型窗口不等于应无限塞入记忆。
            context_max_tokens: 60_000,
            context_eviction_ratio: 0.5,
            staging_roll_hours: 1,
            rag_top_k: 5,
            review_high_risk_only: true,
            snapshot_on_context_clear: true,
            retention_days: 7,
            // 与实战插件的同主题冲突下限对齐；完全同文去重不受阈值影响。
            conflict_threshold: 0.55,
            // 哈希向量只是词面检索的 tie-breaker，不再与 BM25 等权。
            hybrid_vector_weight: 0.1,
        }
    }
}

impl Config {
    /// 使用指定 workspace 的默认配置。
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            ..Self::default()
        }
    }

    /// 校验所有字段。非法配置返回 [`MemoryError::Config`]。
    pub fn validate(&self) -> Result<()> {
        if self.workspace.as_os_str().is_empty() {
            return Err(MemoryError::Config("workspace 不能为空".into()));
        }
        if self.context_max_tokens == 0 {
            return Err(MemoryError::Config("context_max_tokens 必须大于 0".into()));
        }
        if !(self.context_eviction_ratio.is_finite()
            && self.context_eviction_ratio > 0.0
            && self.context_eviction_ratio <= 1.0)
        {
            return Err(MemoryError::Config(
                "context_eviction_ratio 必须在 (0.0, 1.0] 范围内".into(),
            ));
        }
        if !(1..=24).contains(&self.staging_roll_hours) {
            return Err(MemoryError::Config(
                "staging_roll_hours 必须是 1~24 之间的整数".into(),
            ));
        }
        if self.rag_top_k == 0 {
            return Err(MemoryError::Config("rag_top_k 必须大于 0".into()));
        }
        if self.retention_days == 0 {
            return Err(MemoryError::Config("retention_days 必须大于 0".into()));
        }
        if !(self.conflict_threshold.is_finite() && (0.0..=1.0).contains(&self.conflict_threshold))
        {
            return Err(MemoryError::Config(
                "conflict_threshold 必须在 [0.0, 1.0] 范围内".into(),
            ));
        }
        if !(self.hybrid_vector_weight.is_finite()
            && (0.0..=1.0).contains(&self.hybrid_vector_weight))
        {
            return Err(MemoryError::Config(
                "hybrid_vector_weight 必须在 [0.0, 1.0] 范围内".into(),
            ));
        }
        Ok(())
    }

    /// 设置上下文 token 上限。
    pub fn with_context_max_tokens(mut self, value: usize) -> Self {
        self.context_max_tokens = value;
        self
    }

    /// 设置超出上限时的淘汰比例。
    pub fn with_context_eviction_ratio(mut self, value: f64) -> Self {
        self.context_eviction_ratio = value;
        self
    }

    /// 设置临时流水滚动小时数。
    pub fn with_staging_roll_hours(mut self, value: u32) -> Self {
        self.staging_roll_hours = value;
        self
    }

    /// 设置检索默认条数。
    pub fn with_rag_top_k(mut self, value: usize) -> Self {
        self.rag_top_k = value;
        self
    }

    /// 设置是否只审查高风险决策。
    pub fn with_review_high_risk_only(mut self, value: bool) -> Self {
        self.review_high_risk_only = value;
        self
    }

    /// 设置清空上下文前是否自动快照。
    pub fn with_snapshot_on_context_clear(mut self, value: bool) -> Self {
        self.snapshot_on_context_clear = value;
        self
    }

    /// 设置临时流水保留天数。
    pub fn with_retention_days(mut self, value: u32) -> Self {
        self.retention_days = value;
        self
    }

    /// 设置知识相似文本冲突阈值（`0` 关闭相似拦截）。
    pub fn with_conflict_threshold(mut self, value: f64) -> Self {
        self.conflict_threshold = value;
        self
    }

    /// 设置 hybrid 融合中的向量通道权重。
    pub fn with_hybrid_vector_weight(mut self, value: f64) -> Self {
        self.hybrid_vector_weight = value;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let config = Config::default();
        assert!(config.validate().is_ok());
        assert_eq!(config.context_max_tokens, 60_000);
        assert_eq!(config.rag_top_k, 5);
        assert_eq!(config.conflict_threshold, 0.55);
        assert_eq!(config.hybrid_vector_weight, 0.1);
        assert!(config.snapshot_on_context_clear);
    }

    #[test]
    fn invalid_values_are_rejected() {
        let bad = [
            Config::new("").with_context_max_tokens(0),
            Config::new("w").with_context_eviction_ratio(0.0),
            Config::new("w").with_context_eviction_ratio(1.5),
            Config::new("w").with_context_eviction_ratio(f64::NAN),
            Config::new("w").with_staging_roll_hours(0),
            Config::new("w").with_staging_roll_hours(25),
            Config::new("w").with_rag_top_k(0),
            Config::new("w").with_retention_days(0),
            Config::new("w").with_conflict_threshold(1.1),
            Config::new("w").with_hybrid_vector_weight(-0.1),
        ];
        for config in bad {
            match config.validate() {
                Err(MemoryError::Config(_)) => {}
                other => panic!("expected Config error, got {other:?}"),
            }
        }
    }

    #[test]
    fn builders_apply_values() {
        let config = Config::new("data")
            .with_context_max_tokens(100)
            .with_context_eviction_ratio(0.25)
            .with_staging_roll_hours(6)
            .with_rag_top_k(3)
            .with_review_high_risk_only(false)
            .with_snapshot_on_context_clear(false)
            .with_retention_days(2)
            .with_conflict_threshold(0.0)
            .with_hybrid_vector_weight(0.3);
        assert!(config.validate().is_ok());
        assert_eq!(config.workspace, PathBuf::from("data"));
        assert_eq!(config.context_max_tokens, 100);
        assert_eq!(config.staging_roll_hours, 6);
        assert!(!config.review_high_risk_only);
        assert_eq!(config.conflict_threshold, 0.0);
    }
}
