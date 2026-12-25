use clap::Parser;
use omega::*;
use omega_host::{HostOptions, Project, image_file};
use serde_json::json;
use std::{fs, path::PathBuf};
#[derive(Parser)]
struct Args {
    #[arg(long)]
    workspace_root: Option<PathBuf>,
    #[arg(long)]
    allow_write: bool,
    #[command(flatten)]
    host: HostOptions,
}
#[tokio::test]
async fn rules_are_opt_in_nested_and_skills_load_only_when_selected() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let child = root.join("mod");
    for (folder, id) in [(root, "top-rule"), (child.as_path(), "inner-rule")] {
        fs::create_dir_all(folder.join(".omega/skills/review")).unwrap();
        fs::write(folder.join("AGENTS.md"), id).unwrap();
        fs::write(folder.join(".omega/skills/review/SKILL.md"),format!("---\nname: review\ndescription: review code\nallowed-tools: [\"read_file\"]\n---\nbody-{id}")).unwrap();
    }
    fs::create_dir_all(child.join(".omega/prompts")).unwrap();
    fs::write(child.join(".omega/prompts/fix.md"), "verify behavior").unwrap();
    let project = Project::discover(root, &child).unwrap();
    assert_eq!(
        project.sources()["skills"][0]["source"],
        "mod/.omega/skills"
    );
    assert!(Project::discover(&child, root).is_err());
    for enabled in 0..=2 {
        let model = ScriptedModel::new([vec![Frame::Text("ok".into()), Frame::Done]]);
        let mut host = Args::parse_from(["test"]).host;
        host.trust_project = enabled > 0;
        host.project_dir = Some(child.clone());
        if enabled == 2 {
            host.skill.push("review".into());
            host.template = Some("fix".into())
        }
        let rt = host
            .configure(Runtime::builder(model.clone()), Some(root), true)
            .unwrap()
            .build()
            .unwrap();
        rt.start("s", "examine", "c").unwrap().wait().await.unwrap();
        let requests = model.requests();
        let Event::Started(text) = &requests[0].history[0] else {
            panic!()
        };
        assert_eq!(text.contains("top-rule"), enabled > 0);
        assert_eq!(text.contains("body-inner-rule"), enabled == 2);
        assert!(!text.contains("body-top-rule"));
        if enabled > 0 {
            assert!(text.find("top-rule") < text.find("inner-rule"))
        }
        if enabled == 2 {
            assert!(text.contains("verify behavior"));
            assert_eq!(requests[0].tools.len(), 1);
            assert_eq!(requests[0].tools[0].name, "read_file");
        }
    }
}
#[test]
fn profiles_pin_credentials_and_never_serialize_values() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("catalog.json");
    let token = temp.path().join("token");
    let settings = json!({"model":"vision-a","protocol":"chat","endpoint":"https://a.example","token_file":token,"context_window":8192,"max_tokens":512,"vision":true});
    let mut other = settings.clone();
    other["endpoint"] = json!("https://b.example");
    fs::write(&file, json!({"a":settings,"b":other}).to_string()).unwrap();
    let mut host = Args::parse_from(["test"]).host;
    host.models_file = Some(file.clone());
    assert!(host.model_list().is_err());
    other["token_file"] = json!(null);
    other["vision"] = json!(false);
    fs::write(&file, json!({"a":settings,"b":other}).to_string()).unwrap();
    for (url, expires, works) in [
        ("https://b.example", 4102444800u64, false),
        ("https://a.example", 0, false),
        ("https://a.example", 4102444800, true),
    ] {
        fs::write(
            &token,
            json!({"resource":url,"expires_at":expires,"access_token":"secret-marker"}).to_string(),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(host.select_model("a").is_ok(), works);
    }
    assert!(
        host.model("unused", "unused", false)
            .unwrap()
            .supports_images()
    );
    assert!(!host.version("v".into()).contains("secret-marker"));
    assert!(
        !host
            .model_list()
            .unwrap()
            .to_string()
            .contains("secret-marker")
    );
    host.select_model("b").unwrap();
    assert!(!host.vision().unwrap());
    assert!(host.select_model("bad").is_err());
    assert_eq!(host.profile.as_deref(), Some("b"));
    fs::remove_file(token).unwrap();
    assert!(host.select_model("a").is_err());
}
#[test]
fn attachments_require_an_in_workspace_regular_image() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("pic.png"),
        include_bytes!("../../../assets/omega-256.png"),
    )
    .unwrap();
    fs::write(root.join("fake.png"), b"text").unwrap();
    assert!(image_file(&root, "pic.png".as_ref()).unwrap().is_image());
    assert!(image_file(&root, "fake.png".as_ref()).is_err());
    assert!(image_file(&root, "../other.png".as_ref()).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("pic.png", root.join("linked.png")).unwrap();
        assert!(image_file(&root, "linked.png".as_ref()).is_err());
    }
}
