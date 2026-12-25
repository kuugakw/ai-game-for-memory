//! 决策审查：正反合 + 可审计记录。
//!
//! **重要设计变更（相对 Python 原型）**：原型按“理由文本长度”决定批准与否，
//! 模型只要把正 / 反理由写得更长就能改变结论——这是 dsh-ai-for-memory 插件已经
//! 明确修掉的缺陷。本模块保留长度占比作为**审计字段**，但**不再让它参与判定**：
//! - 任何 `irreversible = true` 的决策一律拒绝（不论风险标签）；
//! - 低风险直接放行；中风险仅在 `review_high_risk_only = false` 时审查；
//! - 需要审查时必须给出正反两面的理由、明确是否可逆；可逆还必须说明恢复路径；
//! - 结构信息不足 → `needs_more_info`，绝不替调用方编造理由；
//! - 只有明确声明 `irreversible = false` 且给出 `recoverable_via` 才批准。
//!
//! 这仍然只是**调用方声明驱动的审查流程**，不是安全边界：宿主仍需判断风险标签是否诚实。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};
use crate::model::{ReviewOutcome, RiskLevel};
use crate::util;

/// 做出结论所经过的那道规则闸门。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionGate {
    /// 低风险 / 配置为无需审查的中风险，自动放行。
    Auto,
    /// 被标记为不可逆，直接拒绝。
    Irreversible,
    /// 缺少正面和 / 或反面理由。
    MissingSides,
    /// 没有声明是否可逆。
    MissingIrreversible,
    /// 声明可逆但没有给出恢复路径。
    MissingRecovery,
    /// 声明可逆且给出了恢复路径。
    Recoverable,
}

impl DecisionGate {
    /// 规范字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Irreversible => "irreversible",
            Self::MissingSides => "missing_sides",
            Self::MissingIrreversible => "missing_irreversible",
            Self::MissingRecovery => "missing_recovery",
            Self::Recoverable => "recoverable",
        }
    }
}

/// 仅用于审计的统计量；**不参与**批准 / 拒绝判定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionAudit {
    /// 正面理由字符占比。
    pub thesis_weight: f64,
    /// 反面理由字符占比。
    pub antithesis_weight: f64,
    /// `antithesis_weight × risk_multiplier`（仅审计）。
    pub risk_adjusted_score: f64,
    /// 风险乘数（仅审计）。
    pub risk_multiplier: f64,
    /// 风险等级。
    pub risk_level: RiskLevel,
    /// 正面理由字符数。
    pub thesis_length: usize,
    /// 反面理由字符数。
    pub antithesis_length: usize,
    /// 恒为 `true`：这些数字只用于审计留痕。
    pub advisory_only: bool,
    /// 本次结论实际经过的闸门。
    pub gate: DecisionGate,
}

/// 一次决策审查请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRequest {
    /// 要做 / 已做的决策内容。
    pub decision_text: String,
    /// 风险等级。
    pub risk_level: RiskLevel,
    /// 正面理由（支持做）。
    #[serde(default)]
    pub thesis: Option<String>,
    /// 反面理由（反对做 / 风险）。
    #[serde(default)]
    pub antithesis: Option<String>,
    /// 操作是否不可逆；`None` 表示调用方尚未声明。
    #[serde(default)]
    pub irreversible: Option<bool>,
    /// 若可逆：如何回滚 / 恢复。
    #[serde(default)]
    pub recoverable_via: String,
}

impl DecisionRequest {
    /// 创建请求（尚未声明是否可逆、没有理由）。
    pub fn new(decision_text: impl Into<String>, risk_level: RiskLevel) -> Self {
        Self {
            decision_text: decision_text.into(),
            risk_level,
            thesis: None,
            antithesis: None,
            irreversible: None,
            recoverable_via: String::new(),
        }
    }

    /// 设置正面理由。
    pub fn thesis(mut self, thesis: impl Into<String>) -> Self {
        self.thesis = Some(thesis.into());
        self
    }

    /// 设置反面理由。
    pub fn antithesis(mut self, antithesis: impl Into<String>) -> Self {
        self.antithesis = Some(antithesis.into());
        self
    }

    /// 声明操作是否不可逆。
    pub fn irreversible(mut self, irreversible: bool) -> Self {
        self.irreversible = Some(irreversible);
        self
    }

    /// 声明可逆时的恢复路径。
    pub fn recoverable_via(mut self, recoverable_via: impl Into<String>) -> Self {
        self.recoverable_via = recoverable_via.into();
        self
    }
}

/// 一条可审计的决策审查记录（也是 [`DecisionStore::review`] 的返回值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionReview {
    /// 决策 ID（也是 review 文件名）。
    pub decision_id: String,
    /// 决策内容。
    pub decision_text: String,
    /// 风险等级。
    pub risk_level: RiskLevel,
    /// 正面理由（已 trim）。
    pub thesis: String,
    /// 反面理由（已 trim）。
    pub antithesis: String,
    /// 调用方声明的可逆性。
    pub irreversible: Option<bool>,
    /// 声明的恢复路径。
    pub recoverable_via: String,
    /// 是否真正走了审查（自动放行为 `false`）。
    pub reviewed: bool,
    /// 是否批准。
    pub approved: bool,
    /// 结论枚举。
    pub outcome: ReviewOutcome,
    /// 人可读的结论说明 / 综合意见。
    pub reason: String,
    /// 仅供审计的统计量。
    pub audit: DecisionAudit,
    /// 记录时间（RFC 3339）。
    pub timestamp: String,
}

/// 决策审查存储。
pub struct DecisionStore {
    reviews_dir: PathBuf,
    review_high_risk_only: bool,
}

impl DecisionStore {
    /// 打开（或创建）`<workspace>/workflow/reviews/`。
    pub(crate) fn new(workspace: &Path, review_high_risk_only: bool) -> Result<Self> {
        let reviews_dir = workspace.join("workflow").join("reviews");
        fs::create_dir_all(&reviews_dir)?;
        Ok(Self {
            reviews_dir,
            review_high_risk_only,
        })
    }

    /// 审查记录目录。
    pub fn reviews_dir(&self) -> &Path {
        &self.reviews_dir
    }

    /// 当前配置下某风险等级是否需要进入审查。
    pub fn should_review(&self, risk_level: RiskLevel) -> bool {
        if self.review_high_risk_only {
            risk_level == RiskLevel::High
        } else {
            matches!(risk_level, RiskLevel::Medium | RiskLevel::High)
        }
    }

    /// 评估并落盘一条决策审查记录。
    pub fn review(&mut self, request: DecisionRequest) -> Result<DecisionReview> {
        let decision_text = request.decision_text.trim().to_string();
        if decision_text.is_empty() {
            return Err(MemoryError::InvalidInput(
                "decision_text 必须为非空字符串".into(),
            ));
        }
        let risk = request.risk_level;
        let thesis = request.thesis.unwrap_or_default().trim().to_string();
        let antithesis = request.antithesis.unwrap_or_default().trim().to_string();
        let irreversible = request.irreversible;
        let recoverable_via = request.recoverable_via.trim().to_string();

        let (reviewed, approved, outcome, gate, reason): (
            bool,
            bool,
            ReviewOutcome,
            DecisionGate,
            String,
        ) = if irreversible == Some(true) {
            (
                    true,
                    false,
                    ReviewOutcome::Rejected,
                    DecisionGate::Irreversible,
                    "操作被标记为不可逆（irreversible=true），高风险审查拒绝放行；请先拆成可恢复的小步骤，或由用户明确授权。".to_string(),
                )
        } else if risk == RiskLevel::Low
            || (risk == RiskLevel::Medium && self.review_high_risk_only)
        {
            (
                false,
                true,
                ReviewOutcome::Approved,
                DecisionGate::Auto,
                format!("{risk} 风险决策在当前配置下无需审查，自动放行"),
            )
        } else if thesis.is_empty() || antithesis.is_empty() {
            (
                true,
                false,
                ReviewOutcome::NeedsMoreInfo,
                DecisionGate::MissingSides,
                "缺少正面和/或反面理由，无法完成正反合审查；请补充 thesis 与 antithesis 后重试。"
                    .to_string(),
            )
        } else if irreversible.is_none() {
            (
                    true,
                    false,
                    ReviewOutcome::NeedsMoreInfo,
                    DecisionGate::MissingIrreversible,
                    "缺少 irreversible（true/false）。高风险闸门不再按理由长度判断，请明确操作是否可逆；可逆时还要给出 recoverable_via。".to_string(),
                )
        } else if recoverable_via.is_empty() {
            (
                    true,
                    false,
                    ReviewOutcome::NeedsMoreInfo,
                    DecisionGate::MissingRecovery,
                    "irreversible=false 但缺少 recoverable_via；请写明如何回滚 / 恢复（备份、快照、重新部署等）。".to_string(),
                )
        } else {
            (
                true,
                true,
                ReviewOutcome::Approved,
                DecisionGate::Recoverable,
                format!("irreversible=false，可恢复路径：{recoverable_via}"),
            )
        };

        let audit = audit_weights(&thesis, &antithesis, risk, gate);
        let timestamp = util::now_timestamp();
        // 64 位标识降低碰撞，再在写盘前确认文件名未占用，避免覆盖历史审查记录。
        let decision_id = loop {
            let candidate = format!("decision_{}", util::unique_hex(16));
            let candidate_path = self
                .reviews_dir
                .join(format!("{}.json", util::safe_stem(&candidate, "decision")));
            if !candidate_path.try_exists()? {
                break candidate;
            }
        };
        let review = DecisionReview {
            decision_id: decision_id.clone(),
            decision_text,
            risk_level: risk,
            thesis,
            antithesis,
            irreversible,
            recoverable_via,
            reviewed,
            approved,
            outcome,
            reason,
            audit,
            timestamp,
        };
        let path = self.reviews_dir.join(format!(
            "{}.json",
            util::safe_stem(&decision_id, "decision")
        ));
        util::write_json_atomic(&path, &review)?;
        Ok(review)
    }

    /// 删除所有审查记录；返回删除的文件数。
    pub fn clear_all(&mut self) -> Result<usize> {
        let entries = match fs::read_dir(&self.reviews_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        let mut removed = 0;
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                match fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
        Ok(removed)
    }
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn audit_weights(
    thesis: &str,
    antithesis: &str,
    risk: RiskLevel,
    gate: DecisionGate,
) -> DecisionAudit {
    let thesis_length = thesis.chars().count();
    let antithesis_length = antithesis.chars().count();
    let total = thesis_length + antithesis_length;
    let thesis_weight = if total > 0 {
        thesis_length as f64 / total as f64
    } else {
        0.0
    };
    let antithesis_weight = if total > 0 {
        antithesis_length as f64 / total as f64
    } else {
        0.0
    };
    let risk_multiplier = match risk {
        RiskLevel::Low => 1.0,
        RiskLevel::Medium => 1.2,
        RiskLevel::High => 1.5,
    };
    DecisionAudit {
        thesis_weight: round4(thesis_weight),
        antithesis_weight: round4(antithesis_weight),
        risk_adjusted_score: round4(antithesis_weight * risk_multiplier),
        risk_multiplier,
        risk_level: risk,
        thesis_length,
        antithesis_length,
        advisory_only: true,
        gate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_weights_are_advisory_only() {
        let audit = audit_weights(
            "理由一二三",
            "理由一",
            RiskLevel::High,
            DecisionGate::Recoverable,
        );
        assert!(audit.advisory_only);
        assert_eq!(audit.thesis_length, 5);
        assert_eq!(audit.antithesis_length, 3);
        assert!((audit.thesis_weight - 0.625).abs() < 1e-9);
        assert!((audit.antithesis_weight - 0.375).abs() < 1e-9);
        assert!((audit.risk_adjusted_score - 0.5625).abs() < 1e-9);
        assert_eq!(audit.risk_multiplier, 1.5);
    }
}
