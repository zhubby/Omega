use omega_core::*;
use proptest::prelude::*;

proptest! {
    #[test]
    fn replay_preserves_every_prefix(names in prop::collection::vec("[a-z]{1,8}", 0..16)) {
        let mut events=vec![Event::Started("query".into())];
        for name in names {
            let call=Call{id:"provider-id".into(),name,args:serde_json::json!({})};
            events.push(Event::Assistant(Reply{text:String::new(),calls:vec![call]}));
            events.push(Event::ToolResult{id:"provider-id".into(),output:Ok(serde_json::json!(42))});
        }
        events.push(Event::Assistant(Reply{text:"done".into(),calls:vec![]}));
        events.push(Event::Ended(Outcome::Completed("done".into())));
        let mut state=State::default();
        for (index,event) in events.iter().enumerate(){
            state.apply(event).unwrap();
            let bytes=serde_json::to_vec(&events[..=index]).unwrap();
            let decoded:Vec<Event>=serde_json::from_slice(&bytes).unwrap();
            prop_assert_eq!(State::replay(&decoded).unwrap(),state.clone());
        }
        prop_assert!(state.apply(&Event::Ended(Outcome::Cancelled)).is_err());
    }
}
