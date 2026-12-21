use cap_std::fs::Dir;
use omega::*;
use serde_json::{Value, json};
use std::io::Write;

struct Workspace(Dir);
#[async_trait]
impl Executor for Workspace {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        let args = &action.call().args;
        let mut options = cap_std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        self.0
            .open_with(args["path"].as_str().ok_or("missing path")?, &options)
            .and_then(|mut file| {
                file.write_all(args["text"].as_str().unwrap_or_default().as_bytes())
            })
            .map_err(|error| error.to_string())?;
        Ok(json!(true))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root)?;
    for (path, allowed) in [("denied", false), ("../escape", true), ("note", true)] {
        let call = Call {
            id: "id".into(),
            name: "write".into(),
            args: json!({"path":path,"text":"hello"}),
        };
        let model = ScriptedModel::new([
            vec![Frame::Call(call), Frame::Done],
            vec![Frame::Text("done".into()), Frame::Done],
        ]);
        let directory = Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        let runtime=Runtime::builder(model).policy(move |_:&Call|allowed).tool(ToolSpec::new("write",json!({"type":"object","required":["path","text"],"properties":{"path":{"type":"string"},"text":{"type":"string"}}})),Workspace(directory)).build()?;
        let run = runtime.start("workspace", "write", "request")?;
        run.wait().await?;
        assert_eq!(
            matches!(&run.events()?[2], Event::ToolResult { output: Ok(_), .. }),
            path == "note"
        );
    }
    assert!(!root.join("denied").exists());
    assert!(!temp.path().join("escape").exists());
    assert_eq!(std::fs::read_to_string(root.join("note"))?, "hello");
    Ok(())
}
