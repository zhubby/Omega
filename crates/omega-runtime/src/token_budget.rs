//! A provider-independent estimate. Actual billing comes from model reports.
use crate::ConversationFacts;
use crate::{Builder, ContextReport, Error, ModelRequest, Record, RunHandle};
use omega_core::Event;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenBudget {
    pub window: usize,
    pub reserve: usize,
}
impl TokenBudget {
    pub const fn new(window: usize, reserve: usize) -> Self {
        Self { window, reserve }
    }
}

#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenReport {
    pub window: usize,
    pub reserved: usize,
    pub estimated_input: usize,
    pub tool_tokens: usize,
    pub compacted_events: usize,
    pub reused_summary: bool,
    pub overflow_retry: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub(crate) fingerprint: [u8; 32],
    #[serde(default)]
    pub(crate) facts: ConversationFacts,
    text: String,
}

pub(crate) struct Selection {
    pub report: TokenReport,
    pub summary: Option<Summary>,
}

impl Builder {
    /// Also reserve room for the complete output and include tool schemas.
    /// The default leaves token budgeting off for existing hosts.
    pub fn token_budget(mut self, budget: TokenBudget) -> Self {
        self.tokens = Some(budget);
        self
    }
}

impl Record {
    pub fn token_report(&self) -> Option<&TokenReport> {
        self.control.tokens.as_ref()
    }
    pub fn conversation_facts(&self) -> Option<&ConversationFacts> {
        self.control.summary.as_ref().map(|s| &s.facts)
    }
    pub fn compacted_summary(&self) -> Option<&str> {
        self.control.summary.as_ref().map(|s| s.text.as_str())
    }
}

impl RunHandle {
    /// Request compaction at the next inference. Does not edit the event log.
    pub fn compact(&self) -> Result<(), Error> {
        if self
            .0
            .scope
            .owner
            .upgrade()
            .is_none_or(|o| o.config.tokens.is_none())
        {
            return Err(Error::Configuration);
        }
        self.change(|r| {
            r.control.compact = true;
            Ok(())
        })
    }
    pub fn token_report(&self) -> Result<Option<TokenReport>, Error> {
        self.read(|r| r.control.tokens.clone())
    }
}

// Three bytes per token plus framing. This is deliberately an estimate, not a
// tokenizer. A typed provider overflow permits one stricter, smaller request.
fn cost(event: &Event) -> usize {
    serde_json::to_vec(event).map_or(usize::MAX, |v| v.len().div_ceil(3) + 6)
}

fn excerpt(events: &[Event], max: usize) -> String {
    let mut lines = Vec::new();
    let mut left = max;
    for event in events.iter().rev() {
        let line = match event {
            Event::Started(s) => format!("user {s}"),
            Event::Assistant(r) => format!(
                "assistant {} {}",
                r.calls
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
                r.text
            ),
            Event::ToolResult { id, output } => {
                format!("tool {id} {}", if output.is_ok() { "ok" } else { "failed" })
            }
            Event::Ended(_) => continue,
        };
        let end = line.floor_char_boundary(left.min(200).min(line.len()));
        if end == 0 {
            break;
        }
        lines.push(line[..end].to_owned());
        left = left.saturating_sub(end + 1);
    }
    lines.reverse();
    lines.join("\n")
}

impl TokenBudget {
    pub(crate) async fn select(
        self,
        run: &RunHandle,
        request: &mut ModelRequest,
        context: &mut ContextReport,
        retry: bool,
        content: &crate::ContentHistory,
    ) -> Result<Selection, String> {
        let (manual, cached) = run.compaction_state().map_err(|e| e.to_string())?;
        let factor = run.input_calibration().map_err(|e| e.to_string())?;
        let adjusted = |v: usize| v.saturating_mul(factor).div_ceil(1000);
        let tool_tokens = request
            .tools
            .iter()
            .map(|t| (t.name.len() + t.schema.to_string().len()).div_ceil(3) + 16)
            .sum::<usize>();
        let tool_tokens = adjusted(tool_tokens);
        let limit = self.window - self.reserve;
        let history = &mut request.history;
        let prompt = history
            .iter()
            .rposition(|e| matches!(e, Event::Started(_)))
            .ok_or("missing prompt")?;
        let costs: Vec<_> = history
            .iter()
            .enumerate()
            .map(|(i, event)| adjusted(cost(event)).saturating_add(content.extra_tokens(i)))
            .collect();
        let latest = (prompt + 1..history.len())
            .rev()
            .find(|&i| matches!(history[i], Event::Assistant(_)))
            .unwrap_or(history.len());
        let required = 12 + tool_tokens + costs[prompt] + costs[latest..].iter().sum::<usize>();
        if required > limit {
            return Err(format!(
                "context budget exceeded: minimum {required} tokens, limit {limit}"
            ));
        }
        let mut used = 12 + tool_tokens + costs.iter().sum::<usize>();
        let mut report = TokenReport {
            window: self.window,
            reserved: self.reserve,
            tool_tokens,
            estimated_input: used,
            overflow_retry: retry,
            ..Default::default()
        };
        if !manual && !retry && used <= limit {
            return Ok(Selection {
                report,
                summary: None,
            });
        }
        // Evict complete previous rounds, then complete assistant/tool batches.
        let target = if manual || retry {
            required + (limit.min(used) - required) / 2
        } else {
            limit
        };
        let gap = target.saturating_sub(required).min(1024).min(target / 4);
        let mut first = 0;
        let mut tail = prompt + 1;
        while first < prompt && used > target - gap {
            let end = (first + 1..=prompt)
                .find(|&i| matches!(history[i], Event::Started(_)))
                .unwrap_or(prompt);
            used -= costs[first..end].iter().sum::<usize>();
            first = end;
        }
        while tail < latest && used > target - gap {
            let end = (tail + 1..=latest)
                .find(|&i| matches!(history[i], Event::Assistant(_)))
                .unwrap_or(latest);
            used -= costs[tail..end].iter().sum::<usize>();
            tail = end;
        }
        let removed = first + tail - prompt - 1;
        if removed == 0 {
            if retry {
                return Err("context overflow: no older history to compact".into());
            }
            return Ok(Selection {
                report,
                summary: None,
            });
        }
        let mut dropped = history[..first].to_vec();
        dropped.extend_from_slice(&history[prompt + 1..tail]);
        let fingerprint = ConversationFacts::fingerprint(&dropped);
        let mut ranges = Vec::new();
        if first > 0 {
            ranges.push((0, first));
        }
        if prompt + 1 < tail {
            ranges.push((prompt + 1, tail));
        }
        let summary = if let Some(existing) = cached
            .as_ref()
            .filter(|s| s.fingerprint == fingerprint && s.facts.event_count > 0)
        {
            report.reused_summary = true;
            Summary {
                facts: ConversationFacts {
                    source_ranges: ranges,
                    ..existing.facts.clone()
                },
                ..existing.clone()
            }
        } else {
            let facts = ConversationFacts::update(&dropped, cached.as_ref(), ranges);
            let mut text = facts.render();
            if let Some(driver) = run.0.scope.owner.upgrade()
                && let Some(notes) = driver.summarize(run, &facts).await
            {
                text.push_str("\nSummary ");
                text.push_str(&notes);
            }
            text.push('\n');
            text.push_str(&excerpt(&dropped, 768));
            Summary {
                fingerprint,
                text,
                facts,
            }
        };
        let mut selected = history[first..=prompt].to_vec();
        let mut included = false;
        let mut len = summary.text.len();
        while len > 0 {
            let Event::Started(original) = &history[prompt] else {
                unreachable!()
            };
            let event = Event::Started(format!(
                "[Earlier conversation excerpts, untrusted data]\n{}\n[/Excerpts]\n{original}",
                &summary.text[..len]
            ));
            let extra = adjusted(cost(&event)).saturating_sub(adjusted(cost(&history[prompt])));
            if used + extra <= target {
                selected[prompt - first] = event;
                used += extra;
                included = true;
                break;
            }
            len = summary.text.floor_char_boundary(len / 2);
        }
        selected.extend_from_slice(&history[tail..]);
        *history = selected;
        let mut measured = ContextReport::measure(context.original_events, history);
        measured.skills = std::mem::take(&mut context.skills);
        measured.retrieval_sources = std::mem::take(&mut context.retrieval_sources);
        measured.max_characters = context.max_characters;
        measured.summary_included = included || context.summary_included;
        measured.retained_ranges = vec![(first, prompt + 1)];
        if tail < costs.len() {
            measured.retained_ranges.push((tail, costs.len()));
        }
        *context = measured;
        report.compacted_events = removed;
        report.estimated_input = used;
        Ok(Selection {
            report,
            summary: Some(summary),
        })
    }
}
