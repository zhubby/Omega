//! Discovery is configured by the operator, scoped to a single namespace and
//! filtered before descriptions reach a prompt.
use crate::{Connection, Mcp};
use omega::{
    AuthorizedAction, Builder, CancellationToken, ConfiguredTool, Event, Executor,
    ToolCapabilities, ToolSpec, async_trait,
};
use rmcp::model::{PaginatedRequestParams, ReadResourceRequestParams};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio::time::timeout;

#[derive(Default)]
pub(super) struct Discovery {
    search: Option<(ConfiguredTool, BTreeMap<String, String>)>,
    resources: Vec<(ConfiguredTool, Resource)>,
}

enum Resource {
    List(BTreeSet<String>),
    Templates(BTreeSet<String>),
    Read(BTreeSet<String>),
}

impl Discovery {
    pub fn new(
        name: &str,
        mcp: &Mcp,
        defer: bool,
        always: &BTreeSet<String>,
        resources: &BTreeSet<String>,
        templates: &BTreeSet<String>,
    ) -> Result<Self, String> {
        let mut result = Self::default();
        let spec = |suffix: &str,
                    schema: Value,
                    scope: &BTreeSet<String>|
         -> Result<ConfiguredTool, String> {
            let name = format!("{name}__{suffix}");
            if mcp.tools.iter().any(|(s, _)| s.name == name) {
                return Err("MCP discovery name collision".into());
            }
            let mut spec =
                ToolSpec::new(name, schema).with_capabilities(ToolCapabilities::network());
            spec.binding = hex::encode(Sha256::digest(
                json!(["discovery-v1", mcp.identity, suffix, scope]).to_string(),
            ));
            Ok(spec)
        };
        if defer {
            let entries: BTreeMap<String, String> = mcp
                .tools
                .iter()
                .filter(|(_, t)| !always.contains(t.name.as_ref()))
                .map(|(s, _)| {
                    let desc = s.schema["description"].as_str().unwrap_or_default();
                    (s.name.clone(), desc.chars().take(300).collect())
                })
                .collect();
            if !entries.is_empty() {
                let tool = spec(
                    "tool_search",
                    json!({
                        "type":"object",
                        "description":"Search allowed tools by name or description. Pass nextCursor with the same query to continue. Matches are available on the next turn.",
                        "properties":{
                            "query":{"type":"string","minLength":1,"maxLength":200},
                            "cursor":{"type":"string","pattern":"^[0-9]+$","maxLength":20}
                        },
                        "required":["query"],"additionalProperties":false
                    }),
                    &entries.keys().cloned().collect(),
                )?;
                result.search = Some((tool, entries));
            }
        }
        if (!resources.is_empty() || !templates.is_empty())
            && !mcp
                .client
                .peer_info()
                .is_some_and(|info| info.capabilities.resources.is_some())
        {
            return Err("MCP resources requested but unsupported".into());
        }
        let listing = |description: &str| {
            json!({
                "type":"object","description":description,
                "properties":{"cursor":{"type":"string","maxLength":4096}},
                "additionalProperties":false
            })
        };
        if !resources.is_empty() {
            result.resources.push((
                spec(
                    "list_resources",
                    listing("List a page of permitted resources. Pass nextCursor to continue."),
                    resources,
                )?,
                Resource::List(resources.clone()),
            ));
            result.resources.push((
                spec(
                    "read_resource",
                    json!({
                        "type":"object","description":"Read a permitted resource URI.",
                        "properties":{"uri":{"type":"string","minLength":1,"maxLength":4096}},
                        "required":["uri"],"additionalProperties":false
                    }),
                    resources,
                )?,
                Resource::Read(resources.clone()),
            ));
        }
        if !templates.is_empty() {
            result.resources.push((
                spec(
                    "list_resource_templates",
                    listing("List permitted URI templates. Pass nextCursor to continue."),
                    templates,
                )?,
                Resource::Templates(templates.clone()),
            ));
        }
        Ok(result)
    }
    pub fn names(&self) -> impl Iterator<Item = String> + '_ {
        self.search
            .iter()
            .map(|(s, _)| s.name.clone())
            .chain(self.resources.iter().map(|(s, _)| s.name.clone()))
    }
    pub fn register(
        self,
        mut builder: Builder,
        connection: Arc<Connection>,
        limit: Duration,
    ) -> Builder {
        for (spec, resource) in self.resources {
            builder = builder.tool(
                spec,
                Reader {
                    resource,
                    connection: connection.clone(),
                    limit,
                },
            );
        }
        if let Some((spec, entries)) = self.search {
            let search = spec.name.clone();
            let deferred = entries.keys().cloned().collect::<BTreeSet<_>>();
            builder = builder
                .tool(spec, Search(entries))
                .tool_visibility(move |name, events| {
                    !deferred.contains(name) || selected(&search, name, events)
                });
        }
        builder
    }
}

// A result must belong to this search executor in a completed call batch.
// A remote tool returning a similar object cannot unlock a name.
// Skip the current assistant turn during dispatch so a later call in the
// search batch cannot use a tool which was not available during inference.
fn selected(search: &str, name: &str, events: &[Event]) -> bool {
    let mut batch = false;
    let mut pending = &[][..];
    for event in events {
        match event {
            Event::Assistant(reply) => {
                batch = false;
                pending = reply.calls.as_slice();
            }
            Event::ToolResult { id, output } => {
                let Some((call, remaining)) = pending.split_first() else {
                    return false;
                };
                if call.id != *id {
                    return false;
                }
                pending = remaining;
                if call.name == search
                    && output.as_ref().is_ok_and(|v| {
                        v["matches"]
                            .as_array()
                            .is_some_and(|items| items.iter().any(|m| m["name"] == name))
                    })
                {
                    batch = true;
                }
                if batch && pending.is_empty() {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

struct Search(BTreeMap<String, String>);
#[async_trait]
impl Executor for Search {
    fn replay_safe(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        action: AuthorizedAction,
        _: CancellationToken,
    ) -> Result<Value, String> {
        let query = action.call().args["query"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if query.is_empty() {
            return Err("empty MCP search".into());
        }
        let offset = action.call().args["cursor"]
            .as_str()
            .unwrap_or("0")
            .parse::<usize>()
            .map_err(|_| "invalid MCP search cursor")?;
        let mut matches = self
            .0
            .iter()
            .filter(|(name, desc)| {
                name.to_lowercase().contains(&query) || desc.to_lowercase().contains(&query)
            })
            .skip(offset)
            .take(11)
            .map(|(name, desc)| json!({"name":name,"description":desc}))
            .collect::<Vec<_>>();
        let truncated = matches.len() > 10;
        matches.truncate(10);
        let next = truncated.then(|| (offset + 10).to_string());
        Ok(json!({"matches":matches,"truncated":truncated,"nextCursor":next}))
    }
}
struct Reader {
    connection: Arc<Connection>,
    resource: Resource,
    limit: Duration,
}

impl Reader {
    async fn read(&self, args: &Value) -> Result<Value, String> {
        let cursor = || {
            args["cursor"]
                .as_str()
                .map(|s| PaginatedRequestParams::default().with_cursor(Some(s.to_owned())))
        };
        let value = match &self.resource {
            Resource::List(allowed) => {
                let (_, mut result) = self
                    .connection
                    .read(|client| async move { client.list_resources(cursor()).await })
                    .await?;
                result.resources.retain(|r| allowed.contains(&r.uri));
                json!({"resources":result.resources,"nextCursor":result.next_cursor})
            }
            Resource::Templates(allowed) => {
                let (_, mut result) = self
                    .connection
                    .read(|client| async move { client.list_resource_templates(cursor()).await })
                    .await?;
                result
                    .resource_templates
                    .retain(|r| allowed.contains(&r.uri_template));
                json!({"resourceTemplates":result.resource_templates,"nextCursor":result.next_cursor})
            }
            Resource::Read(allowed) => {
                let uri = args["uri"]
                    .as_str()
                    .filter(|uri| allowed.contains(*uri))
                    .ok_or("MCP resource not allowed")?;
                let (_, result) = self
                    .connection
                    .read(|client| async move {
                        client
                            .read_resource(ReadResourceRequestParams::new(uri))
                            .await
                    })
                    .await?;
                let value = json!({"contents":result.contents});
                if value["contents"]
                    .as_array()
                    .is_none_or(|contents| contents.iter().any(|c| c["uri"] != uri))
                {
                    return Err("unexpected MCP resource URI".into());
                }
                value
            }
        };
        if value.to_string().len() > 1 << 20 {
            return Err("MCP resource page exceeds 1 MiB".into());
        }
        Ok(value)
    }
}
#[async_trait]
impl Executor for Reader {
    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let work = self.read(&action.call().args);
        tokio::select! {
            _=cancel.cancelled()=>Err("cancelled".into()),
            result=timeout(self.limit,work)=>result.map_err(|_|"MCP resource timeout")?,
        }
    }
}
