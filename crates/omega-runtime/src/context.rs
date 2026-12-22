use crate::{ContextBuilder, State};
use omega_core::Event;
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextBudget {
    pub max_characters: usize,
}
impl ContextBudget {
    pub fn characters(max_characters: usize) -> Self {
        Self { max_characters }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContextReport {
    #[serde(default)]
    pub max_characters: usize,
    pub original_events: usize,
    pub selected_events: usize,
    pub estimated_characters: usize,
    pub dropped_events: usize,
    #[serde(default)]
    pub retained_ranges: Vec<(usize, usize)>,
    #[serde(default)]
    pub summary_included: bool,
    #[serde(default)]
    pub retrieval_sources: Vec<ContextSourceReport>,
    #[serde(default)]
    pub skills: Vec<crate::SkillReport>,
}
impl ContextReport {
    pub(crate) fn measure(original_events: usize, events: &[Event]) -> Self {
        Self {
            max_characters: 0,
            original_events,
            selected_events: events.len(),
            estimated_characters: size(events),
            dropped_events: original_events.saturating_sub(events.len()),
            retained_ranges: if events.is_empty() {
                Vec::new()
            } else {
                vec![(0, events.len())]
            },
            summary_included: false,
            retrieval_sources: Vec::new(),
            skills: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContextSourceReport {
    pub source: String,
    pub matched: usize,
    pub included: usize,
    pub dropped: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextDocument {
    pub id: String,
    pub text: String,
}
impl ContextDocument {
    pub fn new(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
        }
    }
}

pub trait ContextSource: Send + Sync {
    fn name(&self) -> &str;
    fn search(&self, query: &str) -> Vec<ContextDocument>;
    fn configuration(&self) -> Option<String> {
        None
    }
}

#[derive(Clone, Debug)]
pub struct LiteralContextSource {
    name: String,
    documents: Vec<ContextDocument>,
}
impl LiteralContextSource {
    pub fn new(
        name: impl Into<String>,
        documents: impl IntoIterator<Item = ContextDocument>,
    ) -> Self {
        let mut documents: Vec<_> = documents.into_iter().collect();
        documents.sort_by(|left, right| left.id.cmp(&right.id));
        Self {
            name: name.into(),
            documents,
        }
    }
}
impl ContextSource for LiteralContextSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn search(&self, query: &str) -> Vec<ContextDocument> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        self.documents
            .iter()
            .filter(|document| document.text.to_lowercase().contains(&query))
            .cloned()
            .collect()
    }

    fn configuration(&self) -> Option<String> {
        Some(format!(
            "literal-v1:{}:{:?}",
            self.name,
            self.documents
                .iter()
                .map(|document| (&document.id, &document.text))
                .collect::<Vec<_>>()
        ))
    }
}

#[derive(Clone, Debug)]
pub struct ContextSelection {
    pub events: Vec<Event>,
    pub report: ContextReport,
}

type Summarizer = dyn Fn(&[Event]) -> Result<String, String> + Send + Sync;

#[derive(Clone)]
pub struct ContextManager {
    budget: ContextBudget,
    summarizer: Option<Arc<Summarizer>>,
    sources: Vec<Arc<dyn ContextSource>>,
}
impl fmt::Debug for ContextManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContextManager")
            .field("budget", &self.budget)
            .field("summarizer", &self.summarizer.is_some())
            .field("sources", &self.sources.len())
            .finish()
    }
}
impl ContextManager {
    pub fn new(budget: ContextBudget) -> Self {
        Self {
            budget,
            summarizer: None,
            sources: Vec::new(),
        }
    }
    pub fn with_summarizer(
        mut self,
        summarize: impl Fn(&[Event]) -> Result<String, String> + Send + Sync + 'static,
    ) -> Self {
        self.summarizer = Some(Arc::new(summarize));
        self
    }
    pub fn with_source(mut self, source: impl ContextSource + 'static) -> Self {
        self.sources.push(Arc::new(source));
        self
    }
    pub fn select(&self, history: &[Event]) -> Result<Vec<Event>, String> {
        Ok(self.select_with_report(history)?.events)
    }
    pub fn select_with_report(&self, history: &[Event]) -> Result<ContextSelection, String> {
        self.select_with_query(history, None)
    }
    fn select_with_query(
        &self,
        history: &[Event],
        query: Option<&str>,
    ) -> Result<ContextSelection, String> {
        let mut rounds = Vec::new();
        for (index, event) in history.iter().enumerate() {
            if matches!(event, Event::Started(_)) {
                rounds.push(index);
            }
        }
        if history.is_empty() {
            return Ok(ContextSelection {
                events: vec![],
                report: ContextReport::measure(0, &[]),
            });
        }
        if rounds.first() != Some(&0) {
            return Err("context must start with user input".into());
        }
        let current = *rounds.last().unwrap();
        rounds.push(history.len());
        for bounds in rounds.windows(2) {
            let state =
                State::replay(&history[bounds[0]..bounds[1]]).map_err(|error| error.to_string())?;
            if state.pending().is_some() {
                return Err("incomplete context tool batch".into());
            }
        }

        let limit = self.budget.max_characters;
        let mut used = size(&history[current..=current]);
        let mut tail = history.len();
        for index in (current + 1..history.len()).rev() {
            if !matches!(history[index], Event::Assistant(_)) {
                continue;
            }
            let batch = size(&history[index..tail]);
            if used + batch > limit && tail != history.len() {
                break;
            }
            used += batch;
            tail = index;
        }
        if tail == history.len() {
            tail = current + 1;
            used += size(&history[tail..]);
        }
        if used > limit {
            return Err(format!(
                "context budget exceeded: need {used} characters, limit {limit}"
            ));
        }
        let mut first = current;
        if tail == current + 1 {
            for &start in rounds.iter().rev().skip(2) {
                let cost = size(&history[start..first]);
                if used + cost > limit {
                    break;
                }
                first = start;
                used += cost;
            }
        }
        let mut events = history[first..=current].to_vec();
        events.extend_from_slice(&history[tail..]);
        let dropped_events = history.len() - events.len();
        let mut summary_included = false;
        let mut retrieval_sources = Vec::new();
        let current_offset = current - first;
        if let (Event::Started(input), Event::Started(original)) =
            (&mut events[current_offset], &history[current])
        {
            let query = query.unwrap_or(original);
            for source in &self.sources {
                let matches = source.search(query);
                let matched = matches.len();
                let mut included = 0;
                for document in matches {
                    let prefix = format!(
                        "\n[Context:{}]\n{}: {}",
                        source.name(),
                        document.id,
                        document.text
                    );
                    let cost = prefix.chars().count();
                    if used + cost > limit {
                        break;
                    }
                    input.push_str(&prefix);
                    used += cost;
                    included += 1;
                }
                retrieval_sources.push(ContextSourceReport {
                    source: source.name().into(),
                    matched,
                    included,
                    dropped: matched.saturating_sub(included),
                });
            }
        }
        if dropped_events > 0
            && used < limit
            && let Some(summarize) = &self.summarizer
        {
            let mut omitted = history[..first].to_vec();
            omitted.extend_from_slice(&history[current + 1..tail]);
            let summary = summarize(&omitted)?;
            let prefix = format!("[History summary]\n{summary}\n\n");
            let cost = prefix.chars().count();
            if !summary.trim().is_empty()
                && cost <= limit - used
                && let Event::Started(input) = &mut events[0]
            {
                input.insert_str(0, &prefix);
                used += cost;
                summary_included = true;
            }
        }
        Ok(ContextSelection {
            report: ContextReport {
                max_characters: limit,
                original_events: history.len(),
                selected_events: events.len(),
                estimated_characters: used,
                dropped_events,
                retained_ranges: if dropped_events == 0 {
                    vec![(0, history.len())]
                } else {
                    let mut ranges = vec![(first, current + 1)];
                    if tail < history.len() {
                        ranges.push((tail, history.len()));
                    }
                    ranges
                },
                summary_included,
                retrieval_sources,
                skills: Vec::new(),
            },
            events,
        })
    }
}
impl ContextBuilder for ContextManager {
    fn build(&self, previous: &[Event], state: &State) -> Result<Vec<Event>, String> {
        Ok(self.build_with_report(previous, state)?.events)
    }
    fn build_with_report(
        &self,
        previous: &[Event],
        state: &State,
    ) -> Result<ContextSelection, String> {
        let mut history = previous.to_vec();
        history.extend_from_slice(state.history());
        self.select_with_report(&history)
    }
    fn build_with_query(
        &self,
        previous: &[Event],
        state: &State,
        query: &str,
    ) -> Result<ContextSelection, String> {
        let mut history = previous.to_vec();
        history.extend_from_slice(state.history());
        self.select_with_query(&history, Some(query))
    }
    fn configuration(&self) -> Option<String> {
        Some(format!(
            "characters-v2:{}:{}:{:?}",
            self.budget.max_characters,
            self.summarizer.is_some(),
            self.sources
                .iter()
                .map(|source| source.configuration())
                .collect::<Vec<_>>()
        ))
    }
}

fn size(events: &[Event]) -> usize {
    events
        .iter()
        .map(|event| match event {
            Event::Started(text) => text.chars().count(),
            Event::Assistant(reply) => {
                reply.text.chars().count()
                    + reply
                        .calls
                        .iter()
                        .map(|call| {
                            call.id.chars().count()
                                + call.name.chars().count()
                                + call.args.to_string().chars().count()
                        })
                        .sum::<usize>()
            }
            Event::ToolResult { id, output } => {
                id.chars().count()
                    + match output {
                        Ok(value) => value.to_string().chars().count(),
                        Err(message) => message.chars().count(),
                    }
            }
            Event::Ended(_) => 0,
        })
        .sum()
}
