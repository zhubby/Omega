use omega::*;
use serde_json::{Value, json};

struct Orders;

#[async_trait]
impl Executor for Orders {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        Ok(json!({"id":action.call().args["id"],"status":"已发货"}))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let lookup = Call {
        id: "call-1".into(),
        name: "order".into(),
        args: json!({"id":42}),
    };
    let model = ScriptedModel::new([
        vec![Frame::Call(lookup), Frame::Done],
        vec![Frame::Text("订单 42 已发货。".into()), Frame::Done],
    ]);
    let schema = json!({"type":"object","properties":{"id":{"type":"integer"}},"required":["id"],"additionalProperties":false});
    let runtime = Runtime::builder(model)
        .tool(ToolSpec::new("order", schema), Orders)
        .policy(|call: &Call| call.name == "order" && call.args["id"] == 42)
        .build()?;
    let run = runtime.start("customer-1", "查询订单 42", "request-1")?;
    let outcome = run.wait().await?;
    for event in run.events()? {
        println!("{event:?}");
    }
    assert!(matches!(outcome, Outcome::Completed(_)));
    Ok(())
}
