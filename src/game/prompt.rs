//! 将已召回的 `RecallBundle` 投影为有限预算的模型上下文。
//!
//! 只消费已构造的召回结果做确定性排序、格式化和 token 估算；不写磁盘、不取锁、
//! 不修改游戏状态，也不决定角色可见性。可见性、评分与 pending 叠加由召回路径负责。

use super::*;

impl RecallBundle {
    /// 把召回候选按意图排成有限预算的模型上下文。
    ///
    /// 预算用库的启发式 `estimate_tokens` 估算，不是模型真实 tokenizer；单条不截断而是整体
    /// 省略并记入 `omitted_ids`。提示明确区分事实与角色信念，要求模型不要把有限所知当全知。
    pub fn render_prompt(&self, max_estimated_tokens: usize) -> PromptContext {
        let scene = self.scene.as_ref().map_or_else(
            || "（未设置）".to_string(),
            |scene| {
                let location = scene
                    .location
                    .as_deref()
                    .map_or(String::new(), |location| format!(" / {location}"));
                format!("{}（{}）{location}", scene.name, scene.scene_id)
            },
        );
        let header = format!(
            "【角色】{}（{}）\n【场景】{scene}\n【当前游戏时间】{}\n【记忆规则】以下只代表该角色可获取的记忆，不是全知事实。标注为“信念”的内容可能错误或不完整；不要声称看到了未提供的记忆。\n",
            self.actor_name, self.actor_id, self.game_time
        );
        let mut text = truncate_to_estimated_tokens(&header, max_estimated_tokens);
        let mut included_ids = Vec::new();
        let mut omitted_ids = Vec::new();

        #[derive(Clone, Copy)]
        enum Section {
            Summary,
            Knowledge,
            Episode,
            Commitment,
            Relationship,
        }
        let order: &[Section] = match self.intent {
            RecallIntent::Planning => &[
                Section::Commitment,
                Section::Summary,
                Section::Relationship,
                Section::Episode,
                Section::Knowledge,
            ],
            RecallIntent::Reflection => &[
                Section::Summary,
                Section::Episode,
                Section::Knowledge,
                Section::Commitment,
                Section::Relationship,
            ],
            RecallIntent::Dialogue | RecallIntent::Auto => &[
                Section::Summary,
                Section::Knowledge,
                Section::Episode,
                Section::Commitment,
                Section::Relationship,
            ],
        };

        let mut lines: Vec<(String, String)> = Vec::new();
        for section in order {
            match section {
                Section::Summary => {
                    for summary in &self.summaries {
                        let replaced = summary
                            .superseded_by
                            .as_deref()
                            .map(|id| format!("，已由 {id} 替代"))
                            .unwrap_or_default();
                        let validity = match (summary.valid_from, summary.valid_until) {
                            (None, None) => "不限".to_string(),
                            (Some(from), None) => format!("{from} 起"),
                            (None, Some(until)) => format!("至 {until}"),
                            (Some(from), Some(until)) => format!("{from}..={until}"),
                        };
                        lines.push((
                            format!("summary:{}", summary.summary_id),
                            format!(
                                "- [{}摘要:{}][rev {}][重要度 {}] {}：{}（依据事件：{}；有效游戏时间：{validity}{replaced}）",
                                summary.kind.label(),
                                summary.summary_id,
                                summary.revision,
                                summary.importance,
                                summary.title,
                                summary.summary,
                                summary.episode_ids.join("、"),
                            ),
                        ));
                    }
                }
                Section::Knowledge => {
                    for hit in &self.knowledge {
                        let label = hit.holder.as_deref().map_or_else(
                            || {
                                if hit.verified {
                                    "已确认的客观事实".to_string()
                                } else {
                                    "未确认陈述（不等于客观事实）".to_string()
                                }
                            },
                            |holder| format!("{holder} 的信念（可能不可靠）"),
                        );
                        let verified = if hit.verified {
                            "已确认"
                        } else {
                            "未确认"
                        };
                        lines.push((
                            format!("knowledge:{}", hit.doc_id),
                            format!(
                                "- [知识:{}][{label}][{verified}] {}（重要度 {}）",
                                hit.doc_id, hit.text, hit.importance
                            ),
                        ));
                    }
                }
                Section::Episode => {
                    for hit in &self.episodes {
                        let location = hit.episode.location.as_deref().unwrap_or("未知");
                        let participants = if hit.episode.participants.is_empty() {
                            "无记录".to_string()
                        } else {
                            hit.episode.participants.join("、")
                        };
                        let experience = self
                            .observations
                            .get(&hit.episode.episode_id)
                            .map(|observation| {
                                let source = match (
                                    observation.source_actor_id.as_deref(),
                                    observation.source_note.as_deref(),
                                ) {
                                    (Some(actor), Some(note)) => {
                                        format!("来自 {actor}，来源备注：{note}")
                                    }
                                    (Some(actor), None) => format!("来自 {actor}"),
                                    (None, Some(note)) => note.to_string(),
                                    (None, None) => "未注明来源".to_string(),
                                };
                                let relay = if observation.hop_count > 0 {
                                    format!(
                                        "，转述第 {} 手，根源 {}",
                                        observation.hop_count,
                                        observation.origin_actor_id.as_deref().unwrap_or("未知")
                                    )
                                } else {
                                    String::new()
                                };
                                format!(
                                    "{}（{source}，置信度 {:.2}{relay}）",
                                    observation.channel.label(),
                                    observation.confidence
                                )
                            })
                            .unwrap_or_else(|| {
                                let witnessed =
                                    hit.episode.participants.iter().any(|participant| {
                                        text::canonical_text(participant)
                                            == text::canonical_text(&self.actor_id)
                                    });
                                if witnessed {
                                    "亲历".to_string()
                                } else {
                                    "可访问事件记录（角色未亲历）".to_string()
                                }
                            });
                        lines.push((
                            format!("episode:{}", hit.episode.episode_id),
                            format!(
                                "- [{experience}:{}][游戏时间 {}] {}（地点：{}；参与者：{}；重要度 {}）",
                                hit.episode.episode_id,
                                hit.episode.game_time,
                                hit.episode.summary,
                                location,
                                participants,
                                hit.episode.importance
                            ),
                        ));
                    }
                }
                Section::Commitment => {
                    for commitment in &self.commitments {
                        let due = commitment
                            .due_at
                            .map_or_else(|| "无期限".to_string(), |due| due.to_string());
                        let counterparty = commitment
                            .counterparty
                            .as_deref()
                            .map_or_else(|| "无明确对方".to_string(), str::to_string);
                        let steps = if commitment.steps.is_empty() {
                            String::new()
                        } else {
                            let done = commitment
                                .steps
                                .iter()
                                .filter(|step| step.status == CommitmentStepStatus::Done)
                                .count();
                            let pending: Vec<&str> = commitment
                                .steps
                                .iter()
                                .filter(|step| step.status != CommitmentStepStatus::Done)
                                .map(|step| step.description.as_str())
                                .collect();
                            format!(
                                "；步骤 {done}/{}；未完成：{}",
                                commitment.steps.len(),
                                if pending.is_empty() {
                                    "无".to_string()
                                } else {
                                    pending.join("、")
                                }
                            )
                        };
                        lines.push((
                            format!("commitment:{}", commitment.commitment_id),
                            format!(
                                "- [承诺:{}][{}][{}] {}（负责：{}；对方：{}；到期游戏时间：{}{steps}）",
                                commitment.commitment_id,
                                commitment.kind_label(),
                                commitment.status_label(),
                                commitment.summary,
                                commitment.owner,
                                counterparty,
                                due,
                            ),
                        ));
                    }
                }
                Section::Relationship => {
                    for relationship in &self.relationships {
                        let reason = relationship
                            .last_reason
                            .as_deref()
                            .map(|reason| format!("；最近原因：{reason}"))
                            .unwrap_or_default();
                        let public = relationship
                            .public_attitude
                            .map(|public| {
                                format!(
                                    "；公开立场 信任 {:+.2} / 好感 {:+.2} / 恐惧 {:.2}",
                                    public.trust, public.affinity, public.fear
                                )
                            })
                            .unwrap_or_default();
                        lines.push((
                            format!("relationship:{}->{}", relationship.from, relationship.to),
                            format!(
                                "- [关系] 对 {}：私下 信任 {:+.2} / 好感 {:+.2} / 恐惧 {:.2}{public}{reason}",
                                relationship.to,
                                relationship.attitude.trust,
                                relationship.attitude.affinity,
                                relationship.attitude.fear
                            ),
                        ));
                    }
                    for faction in &self.factions {
                        lines.push((
                            format!("faction:{}", faction.faction_id),
                            format!(
                                "- [阵营] {}（{}）：成员 {}",
                                faction.name,
                                faction.faction_id,
                                faction.members.join("、")
                            ),
                        ));
                    }
                    for reputation in &self.faction_reputations {
                        lines.push((
                            format!(
                                "faction-reputation:{}:{}",
                                reputation.actor_id, reputation.faction_id
                            ),
                            format!(
                                "- [阵营声望] {}：{:+.2}（{}）",
                                reputation.faction_id,
                                reputation.value,
                                reputation.reason.as_deref().unwrap_or("无说明")
                            ),
                        ));
                    }
                }
            }
        }

        for (id, line) in lines {
            let candidate = if text.is_empty() {
                line.clone()
            } else {
                format!("{text}\n{line}")
            };
            if util::estimate_tokens(&candidate) <= max_estimated_tokens {
                text = candidate;
                included_ids.push(id);
            } else {
                omitted_ids.push(id);
            }
        }
        PromptContext {
            estimated_tokens: util::estimate_tokens(&text),
            text,
            included_ids,
            omitted_ids,
        }
    }
}

fn truncate_to_estimated_tokens(text: &str, max_estimated_tokens: usize) -> String {
    if util::estimate_tokens(text) <= max_estimated_tokens {
        return text.to_string();
    }
    if max_estimated_tokens == 0 {
        return String::new();
    }
    let mut output = String::new();
    for character in text.chars() {
        output.push(character);
        if util::estimate_tokens(&output) > max_estimated_tokens {
            output.pop();
            break;
        }
    }
    output
}
