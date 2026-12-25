//! Batch execution is opt-in. Only independently replayable reads without
//! approvals share the fast path. Persist all keys before dispatch and commit
//! the ordered results atomically. Recovery reuses the exact saved tickets.
use super::*;
use futures::stream;

impl Driver {
    pub(super) async fn read_batch(
        &self,
        run: &RunHandle,
        state: &mut State,
    ) -> Result<bool, String> {
        let (ready, mut tickets) = run
            .read(|r| (r.phase == Phase::Ready, r.control.parallel.clone()))
            .map_err(|e| e.to_string())?;
        if !ready {
            return Ok(false);
        }
        let Some(Event::Assistant(reply)) = state.history().last() else {
            return Ok(false);
        };
        if reply.calls.len() < 2 {
            return Ok(false);
        }
        if tickets.is_empty() {
            if self.config.parallelism == 1 {
                return Ok(false);
            }
            // Never partly parallelize a mixed batch across a write barrier.
            for call in &reply.calls {
                let Some(tool) = self.tools.get(&call.name) else {
                    return Ok(false);
                };
                if !tool.spec.parallel
                    || !run.0.scope.tools.contains(&call.name)
                    || !tool.schema.is_valid(&call.args)
                    || !self.allowed(run, call)
                    || self.needs_approval(call, tool)
                    || !tool.executor.replay_safe()
                {
                    return Ok(false);
                }
            }
            for call in &reply.calls {
                let tool = &self.tools[&call.name];
                tickets.push(Ticket {
                    key: uuid::Uuid::new_v4().to_string(),
                    call: call.clone(),
                    principal: "host".into(),
                    expires: u64::MAX,
                    binding: tool.spec.binding.clone(),
                    prepared: tool.executor.prepare(call)?,
                    replay_safe: true,
                });
            }
            run.change(|r| {
                if r.cancelled || r.phase != Phase::Ready {
                    return Err(Error::Stale);
                }
                r.control.parallel = tickets.clone();
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        } else if tickets.len() != reply.calls.len()
            || tickets
                .iter()
                .zip(&reply.calls)
                .any(|(ticket, call)| &ticket.call != call)
        {
            return Err("invalid stored batch".into());
        }
        let results: Vec<_> = stream::iter(tickets)
            .map(|ticket| async move {
                let id = ticket.call.id.clone();
                let output = self.dispatch_read(run, ticket).await;
                Event::ToolResult { id, output }
            })
            .buffered(self.config.parallelism)
            .collect()
            .await;
        for result in &results {
            state.apply(result).map_err(|e| e.to_string())?;
        }
        run.change(|r| {
            if r.cancelled || run.token().is_cancelled() {
                return Err(Error::Stale);
            }
            r.control.parallel.clear();
            r.events.extend(results);
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        Ok(true)
    }

    async fn dispatch_read(
        &self,
        run: &RunHandle,
        ticket: Ticket,
    ) -> Result<serde_json::Value, String> {
        let call = &ticket.call;
        let tool = self.tools.get(&call.name).ok_or("unknown tool")?;
        let cancel = run.token();
        let queued = Instant::now();
        let _permit = if let Some(limit) = &tool.concurrency {
            Some(tokio::select! {
                _=cancel.cancelled()=>return Err("cancelled".into()),
                permit=limit.acquire()=>permit.map_err(|_|"tool concurrency closed")?,
            })
        } else {
            None
        };
        if !tool.spec.parallel
            || !ticket.replay_safe
            || !tool.executor.replay_safe()
            || ticket.binding != tool.spec.binding
            || !tool.schema.is_valid(&call.args)
            || !run.0.scope.tools.contains(&call.name)
            || !self.allowed(run, call)
            || self.needs_approval(call, tool)
            || ticket.is_expired()
            || cancel.is_cancelled()
        {
            return Err("authorization expired or revoked".into());
        }
        run.change(|r| {
            if r.cancelled {
                return Err(Error::Stale);
            }
            r.lifecycle.push(RuntimeEvent::ToolStarted {
                call_id: call.id.clone(),
                name: call.name.clone(),
            });
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        let queued_ms = queued.elapsed().as_millis() as u64;
        let started = Instant::now();
        let action = AuthorizedAction(
            ticket.call,
            ticket.key,
            ticket.prepared,
            run.preview_writer(),
        );
        let attempt = tool.executor.execute(action, cancel.clone());
        let value = AssertUnwindSafe(with_timeout(self.config.tool_timeout, &cancel, attempt))
            .catch_unwind()
            .await
            .map_err(|_| "read tool panicked")?
            .map_err(|_| "tool timeout")??;
        tracing::debug!(target:"omega::runtime",queued_ms,execution_ms=started.elapsed().as_millis() as u64,tool=%redact_identifier(&tool.spec.name),"tool_timing");
        if tool
            .output_schema
            .as_ref()
            .is_some_and(|s| !s.is_valid(&value))
        {
            return Err("invalid output".into());
        }
        Ok(value)
    }
}
