//! 按角色、场景与意图构造只读召回视图。
//!
//! 只消费已提交状态、Hub 检索结果与 pending 有效视图，不写盘、不提交回执，也不改变
//! 使用强度。提示预算投影属于 `prompt.rs`；这里负责可见性、候选合并、解释与排序。

use super::*;
use crate::episode::Episode;

/// 单次召回内按 `(来源, 记忆 ID)` 借用索引的已衰减使用强度，避免排序比较器反复拼接 key。
type UsageStrengths<'a> = BTreeMap<(RecallSource, &'a str), f32>;

/// 角色加权前的轻量 Episode 候选；完整正文与 snippet 只为最终预算内的条目物化。
struct EpisodeCandidate {
    episode_id: String,
    game_time: i64,
    importance: u8,
    score: f64,
    /// 主动观察路径已经按原有规则生成摘要时直接复用；世界检索候选留到入选后生成。
    snippet: Option<String>,
}

fn usage_strength_from(
    strengths: &UsageStrengths<'_>,
    source: RecallSource,
    memory_id: &str,
) -> f32 {
    strengths.get(&(source, memory_id)).copied().unwrap_or(0.0)
}

fn usage_boost_from(strengths: &UsageStrengths<'_>, source: RecallSource, memory_id: &str) -> f64 {
    1.0 + 0.08 * f64::from(usage_strength_from(strengths, source, memory_id))
}

impl GameMemory {
    /// 按角色可访问 scope、当前有效期、当前场景与意图组装召回候选。
    ///
    /// 只返回该角色可访问 scope，以及“客观事实 + 该角色自己的信念”；它不会把其他角色的
    /// `holder` 信念混入。`scope / holder` 仍是宿主声明标签，本保证针对通过 GameMemory 的 API。
    pub fn recall_for(&self, actor_id: &str, options: &RecallOptions) -> Result<RecallBundle> {
        self.ensure_no_pending_load()?;
        let actor_id = actor_id.trim();
        let actor = self
            .state
            .current
            .actors
            .get(actor_id)
            .ok_or_else(|| MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")))?;
        // 空查询 / max_knowledge=0 会跳过知识检索，但不能因此把非法视角当作成功请求。
        if let Some(perspective) = &options.belief_perspective {
            KnowledgeView::new()
                .perspective(perspective.clone())
                .validate()?;
        }
        let now = self.effective_game_time();
        let scene = match options.scene_id.as_deref() {
            Some(scene_id) => Some(
                self.state
                    .current
                    .scene
                    .clone()
                    .filter(|scene| scene.scene_id == scene_id.trim())
                    .ok_or_else(|| {
                        MemoryError::NotFound(format!("场景 `{}` 不存在", scene_id.trim()))
                    })?,
            ),
            None => self.state.current.scene.clone(),
        };
        let query = options.query.trim().to_string();
        let include_closed = options.include_closed;
        if options.observed_only && !options.include_observations {
            return Err(MemoryError::InvalidInput(
                "observed_only=true 与 include_observations=false 不能同时使用".into(),
            ));
        }
        let current_turn = self.effective_turn();
        // NPC 数量增长时，全局状态里的成对关系与观察数量会按 O(N²) 增长。
        // 单角色召回只构造自己的候选闭包，不能先克隆整张全局表再过滤。
        let usage = self.effective_usage_for_actor(&actor.actor_id);
        let strengths: UsageStrengths<'_> = usage
            .iter()
            .filter_map(|(key, entry)| {
                (key == &cognition::usage_key(&actor.actor_id, entry.source, &entry.memory_id))
                    .then_some((
                        (entry.source, entry.memory_id.as_str()),
                        entry.strength(current_turn),
                    ))
            })
            .collect();
        let observations = self.effective_observations_for_actor(&actor.actor_id);
        let best_observations =
            cognition::best_observations_for_actor(&observations, &actor.actor_id);
        let effective_summaries =
            self.effective_summaries_for_actor(actor, options.mode == RecallMode::Character);
        let effective_commitments = self.effective_commitments_for_actor(
            &actor.actor_id,
            options.mode == RecallMode::Character,
        );
        let effective_relationships =
            self.effective_outgoing_relationships_for_actor(&actor.actor_id);
        let faction_reputations: Vec<FactionReputation> = self
            .effective_faction_reputations_for_actor(&actor.actor_id)
            .into_values()
            .collect();
        let factions: Vec<Faction> = self
            .state
            .current
            .factions
            .values()
            .filter(|item| item.members.contains(&actor.actor_id))
            .cloned()
            .collect();
        let suppressions = self.effective_suppressions_for_actor(&actor.actor_id);
        let character_mode = options.mode == RecallMode::Character;

        let mut knowledge = if options.max_knowledge == 0 || query.is_empty() {
            Vec::new()
        } else {
            let mut view = KnowledgeView::new().scopes(actor.accessible_scopes.iter().cloned());
            if character_mode {
                // Character 模式只承认角色自己持有的信念，不把 holder=None 的世界事实当成知识。
                view = view.holder(actor.actor_id.clone());
            } else {
                view = view.facts().holder(actor.actor_id.clone());
            }
            if let Some(perspective) = &options.belief_perspective {
                view = view.perspective(perspective.clone());
            }
            let search = SearchOptions::default()
                // 先多取候选，再应用角色使用强度后重新截断；否则一条原本排在第
                // max_knowledge 之后的高强度记忆永远无法通过角色熟悉度进入上下文。
                .top_k(options.max_knowledge.saturating_mul(4))
                .view(view)
                .as_of(now)
                .include_archived(include_closed);
            self.hub.search(&query, &search)?
        };
        for hit in &mut knowledge {
            hit.score *= usage_boost_from(&strengths, RecallSource::Knowledge, &hit.doc_id);
        }
        knowledge.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.doc_id.cmp(&right.doc_id))
        });
        knowledge.retain(|hit| {
            !suppressions.contains_key(&cognition::usage_key(
                &actor.actor_id,
                RecallSource::Knowledge,
                &hit.doc_id,
            ))
        });
        knowledge.truncate(options.max_knowledge);

        let mut episodes: Vec<(EpisodeHit, f64, String)> = Vec::new();
        if options.max_episodes > 0 {
            let mut by_id: HashMap<String, (EpisodeCandidate, f64, String)> = HashMap::new();
            if !character_mode && !options.observed_only {
                let search = EpisodeSearchOptions::default()
                    // 场景 / 亲历 / 观察 / 使用强度 boost 发生在合并后的全局排序；
                    // 轻量候选取全量，完整正文与 snippet 只在最终截断后物化。
                    .top_k(usize::MAX)
                    .game_time_range(i64::MIN, now)
                    .include_archived(include_closed);
                let scopes: Vec<String> = actor.accessible_scopes.iter().cloned().collect();
                let ranked = self
                    .hub
                    .search_episodes_ranked_in_scopes(&query, &search, &scopes)?;
                for row in ranked {
                    let Some(episode) = self.hub.get_episode(&row.episode_id) else {
                        continue;
                    };
                    let id = row.episode_id;
                    let observation = options
                        .include_observations
                        .then(|| best_observations.get(id.as_str()).copied())
                        .flatten();
                    let (rank, why) = score_episode_candidate(
                        &actor.actor_id,
                        scene.as_ref(),
                        &query,
                        episode,
                        row.score,
                        observation,
                        &strengths,
                    );
                    let replace = by_id.get(&id).is_none_or(|(_, current, _)| rank > *current);
                    if replace {
                        by_id.insert(
                            id.clone(),
                            (
                                EpisodeCandidate {
                                    episode_id: id,
                                    game_time: episode.game_time,
                                    importance: episode.importance,
                                    score: row.score,
                                    snippet: None,
                                },
                                rank,
                                why,
                            ),
                        );
                    }
                }
            }
            // 主动观察可让角色知道不在其 scope 内的事件；只使用已提交 Episode。
            if options.include_observations {
                let query_tokens: BTreeSet<String> = text::tokenize(&query).into_iter().collect();
                let observed_episode_ids: BTreeSet<String> = observations
                    .values()
                    .filter(|observation| {
                        observation.actor_id == actor.actor_id
                            && observation.status == ObservationStatus::Active
                    })
                    .map(|observation| observation.episode_id.clone())
                    .collect();
                for episode_id in observed_episode_ids {
                    if by_id.contains_key(&episode_id) {
                        continue;
                    }
                    let Some(observation) = best_observations.get(episode_id.as_str()).copied()
                    else {
                        continue;
                    };
                    let Some(episode) = self.hub.get_episode(&episode_id) else {
                        continue;
                    };
                    if episode.game_time > now
                        || (!include_closed
                            && episode.status != crate::lifecycle::LifecycleStatus::Active)
                    {
                        continue;
                    }
                    let (score, snippet) = if query.is_empty() {
                        (0.0, episode.summary.chars().take(120).collect::<String>())
                    } else {
                        let searchable = format!(
                            "{} {} {} {} {}",
                            episode.summary,
                            episode.kind,
                            episode.location.as_deref().unwrap_or(""),
                            episode.tags.join(" "),
                            episode.participants.join(" ")
                        );
                        let haystack: BTreeSet<String> =
                            text::tokenize(&searchable).into_iter().collect();
                        let matched = query_tokens
                            .iter()
                            .filter(|token| haystack.contains(*token))
                            .count();
                        if matched == 0 {
                            continue;
                        }
                        (
                            matched as f64,
                            text::snippet(
                                &episode.summary,
                                &query_tokens.iter().cloned().collect::<Vec<_>>(),
                                120,
                            ),
                        )
                    };
                    let (rank, why) = score_episode_candidate(
                        &actor.actor_id,
                        scene.as_ref(),
                        &query,
                        episode,
                        score,
                        Some(observation),
                        &strengths,
                    );
                    let candidate = EpisodeCandidate {
                        episode_id: episode_id.clone(),
                        game_time: episode.game_time,
                        importance: episode.importance,
                        score,
                        snippet: Some(snippet),
                    };
                    by_id.insert(episode_id, (candidate, rank, why));
                }
            }
            if character_mode || options.observed_only {
                by_id.retain(|episode_id, _| {
                    // observed_only 也必须验证整条祖先链。只查“存在 Active 后代”会让
                    // 已撤回祖先的遗留数据在 World 模式重新泄漏。
                    best_observations.contains_key(episode_id.as_str())
                });
            }
            by_id.retain(|episode_id, _| {
                !suppressions.contains_key(&cognition::usage_key(
                    &actor.actor_id,
                    RecallSource::Episode,
                    episode_id,
                )) && !self.episode_is_corrected(episode_id)
            });
            let mut candidates: Vec<(EpisodeCandidate, f64, String)> =
                by_id.into_values().collect();
            let episode_sequences = if candidates.is_empty() {
                HashMap::new()
            } else {
                self.effective_episode_sequences()
            };
            let sequence =
                |episode_id: &str| episode_sequences.get(episode_id).copied().unwrap_or(0);
            if query.is_empty() {
                candidates.sort_by(|left, right| {
                    right
                        .0
                        .game_time
                        .cmp(&left.0.game_time)
                        .then_with(|| right.0.importance.cmp(&left.0.importance))
                        .then_with(|| {
                            usage_strength_from(
                                &strengths,
                                RecallSource::Episode,
                                &right.0.episode_id,
                            )
                            .total_cmp(&usage_strength_from(
                                &strengths,
                                RecallSource::Episode,
                                &left.0.episode_id,
                            ))
                        })
                        .then_with(|| {
                            sequence(&right.0.episode_id).cmp(&sequence(&left.0.episode_id))
                        })
                        .then_with(|| left.0.episode_id.cmp(&right.0.episode_id))
                });
            } else {
                candidates.sort_by(|left, right| {
                    right
                        .1
                        .total_cmp(&left.1)
                        .then_with(|| {
                            sequence(&right.0.episode_id).cmp(&sequence(&left.0.episode_id))
                        })
                        .then_with(|| left.0.episode_id.cmp(&right.0.episode_id))
                });
            }
            candidates.truncate(options.max_episodes);
            let snippet_tokens = text::tokenize(&query);
            episodes = candidates
                .into_iter()
                .map(|(candidate, rank, why)| {
                    let episode = self
                        .hub
                        .get_episode(&candidate.episode_id)
                        .expect("入选 Episode 候选必须仍存在")
                        .clone();
                    let snippet = candidate
                        .snippet
                        .unwrap_or_else(|| text::snippet(&episode.summary, &snippet_tokens, 120));
                    (
                        EpisodeHit {
                            episode,
                            score: candidate.score,
                            snippet,
                        },
                        rank,
                        why,
                    )
                })
                .collect();
        }

        let mut commitments: Vec<(Commitment, usize)> = Vec::new();
        if options.max_commitments > 0 {
            let query_tokens: BTreeSet<String> = text::tokenize(&query).into_iter().collect();
            let planning = options.intent == RecallIntent::Planning;
            for commitment in &effective_commitments {
                let audience = if character_mode {
                    commitment.owner == actor.actor_id
                        || commitment.counterparty.as_deref() == Some(actor.actor_id.as_str())
                        || commitment.known_to.iter().any(|id| id == &actor.actor_id)
                } else {
                    Self::actor_has_scope(actor, &commitment.scope)
                };
                if !audience
                    || suppressions.contains_key(&cognition::usage_key(
                        &actor.actor_id,
                        RecallSource::Commitment,
                        &commitment.commitment_id,
                    ))
                {
                    continue;
                }
                if !include_closed && commitment.status != CommitmentStatus::Open {
                    continue;
                }
                let searchable = format!(
                    "{} {} {}",
                    commitment.commitment_id,
                    commitment.summary,
                    commitment.kind_label()
                );
                let searchable = text::canonical_text(&searchable);
                let term_tokens: BTreeSet<String> =
                    text::tokenize(&searchable).into_iter().collect();
                let matched = query_tokens
                    .iter()
                    .filter(|token| term_tokens.contains(*token))
                    .count();
                if !planning && !query.is_empty() && matched == 0 {
                    continue;
                }
                commitments.push((commitment.clone(), matched));
            }
            commitments.sort_by(|left, right| {
                let due = |commitment: &Commitment| commitment.due_at.unwrap_or(i64::MAX);
                if planning {
                    due(&left.0)
                        .cmp(&due(&right.0))
                        .then_with(|| right.1.cmp(&left.1))
                } else {
                    right
                        .1
                        .cmp(&left.1)
                        .then_with(|| due(&left.0).cmp(&due(&right.0)))
                }
                .then_with(|| {
                    usage_strength_from(
                        &strengths,
                        RecallSource::Commitment,
                        &right.0.commitment_id,
                    )
                    .total_cmp(&usage_strength_from(
                        &strengths,
                        RecallSource::Commitment,
                        &left.0.commitment_id,
                    ))
                })
                .then_with(|| left.0.commitment_id.cmp(&right.0.commitment_id))
            });
            commitments.truncate(options.max_commitments);
        }

        let mut relationships: Vec<(Relationship, String, f32)> = effective_relationships
            .into_iter()
            .map(|relationship| {
                let memory_id = format!("{}->{}", relationship.from, relationship.to);
                let strength =
                    usage_strength_from(&strengths, RecallSource::Relationship, &memory_id);
                (relationship, memory_id, strength)
            })
            .collect();
        relationships.retain(|(_, memory_id, _)| {
            !suppressions.contains_key(&cognition::usage_key(
                &actor.actor_id,
                RecallSource::Relationship,
                memory_id,
            ))
        });
        relationships.sort_by(|left, right| {
            right
                .0
                .attitude
                .salience()
                .total_cmp(&left.0.attitude.salience())
                .then_with(|| right.2.total_cmp(&left.2))
                .then_with(|| left.0.to.cmp(&right.0.to))
        });
        relationships.truncate(options.max_relationships);
        let relationships: Vec<Relationship> = relationships
            .into_iter()
            .map(|(relationship, _, _)| relationship)
            .collect();

        let mut summaries: Vec<(StorySummary, f64)> = Vec::new();
        if options.max_summaries > 0 {
            let query_tokens: BTreeSet<String> = text::tokenize(&query).into_iter().collect();
            for summary in &effective_summaries {
                let audience = if character_mode {
                    Self::actor_has_scope(actor, &summary.scope)
                        && summary.visible_to.iter().any(|id| id == &actor.actor_id)
                } else {
                    Self::actor_has_scope(actor, &summary.scope)
                };
                let evidence_visible = !character_mode
                    || summary.episode_ids.iter().all(|episode_id| {
                        let scope = self.effective_episode_scope(episode_id);
                        scope.as_deref().is_some_and(|scope| {
                            Self::actor_has_scope(actor, scope)
                                || best_observations.contains_key(episode_id.as_str())
                        })
                    });
                if !audience
                    || !evidence_visible
                    || suppressions.contains_key(&cognition::usage_key(
                        &actor.actor_id,
                        RecallSource::Summary,
                        &summary.summary_id,
                    ))
                    || summary
                        .episode_ids
                        .iter()
                        .any(|id| self.episode_is_corrected(id))
                    || !summary.is_effective(now)
                {
                    continue;
                }
                let rank = if query.is_empty() {
                    0.0
                } else {
                    let searchable = format!(
                        "{} {} {}",
                        summary.title,
                        summary.summary,
                        summary.tags.join(" ")
                    );
                    let tokens: BTreeSet<String> =
                        text::tokenize(&searchable).into_iter().collect();
                    let matched = query_tokens
                        .iter()
                        .filter(|token| tokens.contains(*token))
                        .count();
                    if matched == 0 {
                        continue;
                    }
                    matched as f64
                        * (1.0 + f64::from(summary.importance) * 0.05)
                        * usage_boost_from(&strengths, RecallSource::Summary, &summary.summary_id)
                };
                summaries.push((summary.clone(), rank));
            }
            if query.is_empty() {
                summaries.sort_by(|left, right| {
                    right
                        .0
                        .updated_game_time
                        .cmp(&left.0.updated_game_time)
                        .then_with(|| {
                            usage_strength_from(
                                &strengths,
                                RecallSource::Summary,
                                &right.0.summary_id,
                            )
                            .total_cmp(&usage_strength_from(
                                &strengths,
                                RecallSource::Summary,
                                &left.0.summary_id,
                            ))
                        })
                        .then_with(|| right.0.importance.cmp(&left.0.importance))
                        .then_with(|| left.0.summary_id.cmp(&right.0.summary_id))
                });
            } else {
                summaries.sort_by(|left, right| {
                    right
                        .1
                        .total_cmp(&left.1)
                        .then_with(|| right.0.importance.cmp(&left.0.importance))
                        .then_with(|| left.0.summary_id.cmp(&right.0.summary_id))
                });
            }
            summaries.truncate(options.max_summaries);
        }

        let mut explanations = Vec::new();
        for hit in &knowledge {
            let holder = hit.holder.as_deref().map_or_else(
                || {
                    if hit.verified {
                        "已确认的客观事实".to_string()
                    } else {
                        "未确认陈述（不等于客观事实）".to_string()
                    }
                },
                |holder| format!("{holder} 的信念（未必为真）"),
            );
            let strength = usage_strength_from(&strengths, RecallSource::Knowledge, &hit.doc_id);
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: hit.doc_id.clone(),
                source: RecallSource::Knowledge,
                reason: format!(
                    "scope `{}` 可访问；{holder}；有效时间已按当前游戏时间校验；得分 {:.4}{usage_note}",
                    hit.scope, hit.score,
                ),
            });
        }
        for (hit, rank, why) in &episodes {
            let id = &hit.episode.episode_id;
            let observation = options.include_observations.then(|| {
                best_observations
                    .get(id.as_str())
                    .copied()
                    .map(|item| {
                        format!(
                            "；{}观察（来源 {:?} / {:?}，置信度 {:.2}，获知于 {}）",
                            item.channel.label(),
                            item.source_actor_id,
                            item.source_note,
                            item.confidence,
                            item.learned_at
                        )
                    })
                    .unwrap_or_default()
            });
            let observation = observation.unwrap_or_default();
            let strength = usage_strength_from(&strengths, RecallSource::Episode, id);
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: id.clone(),
                source: RecallSource::Episode,
                reason: format!(
                    "scope `{}` 可访问或角色有主动观察；{why}{observation}{usage_note}；综合排序 {rank:.4}",
                    hit.episode.scope,
                ),
            });
        }
        for (commitment, matched) in &commitments {
            let strength = usage_strength_from(
                &strengths,
                RecallSource::Commitment,
                &commitment.commitment_id,
            );
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: commitment.commitment_id.clone(),
                source: RecallSource::Commitment,
                reason: format!(
                    "scope `{}` 可访问；状态 {:?}；关键词命中 {matched}；到期 {:?}；步骤 {}/{}{usage_note}",
                    commitment.scope,
                    commitment.status,
                    commitment.due_at,
                    commitment
                        .steps
                        .iter()
                        .filter(|step| step.status == CommitmentStepStatus::Done)
                        .count(),
                    commitment.steps.len(),
                ),
            });
        }
        for relationship in &relationships {
            let memory_id = format!("{}->{}", relationship.from, relationship.to);
            let strength = usage_strength_from(&strengths, RecallSource::Relationship, &memory_id);
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: memory_id,
                source: RecallSource::Relationship,
                reason: format!(
                    "以 {} 为起点的有向态度；显著度 {:.3}{}{usage_note}",
                    relationship.from,
                    relationship.attitude.salience(),
                    relationship
                        .last_reason
                        .as_deref()
                        .map(|reason| format!("；最近原因：{reason}"))
                        .unwrap_or_default()
                ),
            });
        }
        for (summary, rank) in &summaries {
            let strength =
                usage_strength_from(&strengths, RecallSource::Summary, &summary.summary_id);
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: summary.summary_id.clone(),
                source: RecallSource::Summary,
                reason: format!(
                    "{}摘要；scope `{}` 可访问；有效时间窗命中；依据 {} 条 Episode；排序 {rank:.3}{usage_note}",
                    summary.kind.label(),
                    summary.scope,
                    summary.episode_ids.len()
                ),
            });
        }

        let episode_observations: BTreeMap<String, Observation> = episodes
            .iter()
            .filter_map(|(hit, _, _)| {
                if !options.include_observations {
                    return None;
                }
                let id = &hit.episode.episode_id;
                best_observations
                    .get(id.as_str())
                    .copied()
                    .map(|observation| (id.clone(), observation.clone()))
            })
            .collect();

        let has_receipts = !self.state.current.event_receipts.is_empty()
            || self
                .state
                .pending
                .as_ref()
                .is_some_and(|pending| !pending.event_receipts.is_empty());
        let causality_receipts = if has_receipts
            && episodes
                .iter()
                .any(|(hit, _, _)| hit.episode.caused_by.is_empty())
        {
            self.effective_receipts()
        } else {
            BTreeMap::new()
        };
        let episodes = episodes
            .into_iter()
            .map(|(mut hit, _, _)| {
                // 旧版 Episode 无内建边时从仍保留的接收回执投影，不修改旧事件文件。
                hit.episode.caused_by =
                    Self::episode_causes_with_receipts(&hit.episode, &causality_receipts);
                hit
            })
            .collect();
        Ok(RecallBundle {
            actor_id: actor.actor_id.clone(),
            actor_name: actor.display_name.clone(),
            query,
            intent: options.intent,
            game_time: now,
            scene,
            knowledge,
            episodes,
            commitments: commitments
                .into_iter()
                .map(|(commitment, _)| commitment)
                .collect(),
            relationships,
            summaries: summaries.into_iter().map(|(summary, _)| summary).collect(),
            observations: episode_observations,
            factions,
            faction_reputations,
            explanations,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn score_episode_candidate(
    actor_id: &str,
    scene: Option<&Scene>,
    query: &str,
    episode: &Episode,
    raw_score: f64,
    observation: Option<&Observation>,
    strengths: &UsageStrengths<'_>,
) -> (f64, String) {
    let mut boost = 1.0f64;
    let mut why = format!("检索分 {:.4}", raw_score);
    if let Some(location) = scene.and_then(|scene| scene.location.as_deref()) {
        if episode
            .location
            .as_deref()
            .is_some_and(|value| text::canonical_text(value) == text::canonical_text(location))
        {
            boost += 0.15;
            why.push_str("；同地点 +15%");
        }
    }
    let actor_participated = episode
        .participants
        .iter()
        .any(|participant| text::canonical_text(participant) == text::canonical_text(actor_id));
    if actor_participated {
        boost += 0.10;
        why.push_str("；角色亲历 +10%");
    }
    if scene.is_some_and(|scene| {
        episode.participants.iter().any(|participant| {
            scene
                .participant_ids
                .iter()
                .any(|present| text::canonical_text(participant) == text::canonical_text(present))
        })
    }) {
        boost += 0.05;
        why.push_str("；在场者相关 +5%");
    }
    if let Some(observation) = observation {
        let gain = observation.channel.boost_weight() * f64::from(observation.confidence);
        boost += gain;
        why.push_str(&format!(
            "；{}观察 ×{:.2} +{:.0}%",
            observation.channel.label(),
            observation.confidence,
            gain * 100.0
        ));
        if observation.hop_count > 0 {
            why.push_str(&format!("；转述第 {} 手", observation.hop_count));
        }
    }
    let strength = usage_strength_from(strengths, RecallSource::Episode, &episode.episode_id);
    if strength > 0.0 {
        boost *= 1.0 + 0.08 * f64::from(strength);
        why.push_str(&format!("；角色使用强度 {strength:.3}"));
    }
    let rank = if query.is_empty() {
        boost
    } else {
        raw_score * boost
    };
    (rank, why)
}
