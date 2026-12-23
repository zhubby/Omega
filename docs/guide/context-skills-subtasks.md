# Context, Skills, and Subtasks

## Context

`FullHistory` sends all earlier completed conversations. `ContextManager` bounds model input by character count while preserving complete tool batches.

```rust
let runtime = Runtime::builder(model)
    .context(ContextManager::new(ContextBudget::characters(8_000)))
    .build()?;
```

Context reports include selected ranges, dropped events, summaries, retrieval sources, and enabled skills. Stored events remain intact when model input is trimmed.

## Skills

The CLI discovers one level of trusted `SKILL.md` files. A skill can restrict visible tools and add instructions. Skill changes alter the saved configuration, so resuming with modified content returns `Configuration`.

## Subtasks

Hosts create subtasks explicitly with `Runtime::start_child`. A child inherits narrowed permissions and reserved budget. Completed child results can be reopened from the parent record. A non-replay-safe child blocks parent cancellation until reconciliation completes.

See the [design chapter](../runtime-design.md) for the state machine and ownership model.
