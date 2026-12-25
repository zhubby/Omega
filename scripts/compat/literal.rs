fn main() {
    let _spec = omega::ToolSpec {
        name: "echo".into(),
        binding: "v1".into(),
        schema: serde_json::json!({}),
    };
}
