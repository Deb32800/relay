use relay_agent::fake::FakeMail;
use relay_agent::{Agent, AgentConfig, Event, Hub, SkillStore};
use relay_llm::Scripted;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

const FULL_PLAN: &str = r#"open "mail"
expect window "Inbox"
invoke "New mail" button
expect exists "To" edit
set "To" edit "ravi@example.com"
set "Subject" edit "Weekly report"
set "Body" "Numbers attached."
invoke "Send" button
expect gone "Send" button
done "Sent the weekly report to Ravi""#;

fn agent(replies: Vec<&str>, hub: Hub, skills: SkillStore) -> Agent {
    let p = Scripted::new(replies.into_iter().map(String::from).collect(), Duration::ZERO);
    let cfg = AgentConfig { check_timeout: Duration::from_secs(2), ..Default::default() };
    Agent::new(Arc::new(p), hub, skills, cfg)
}

fn stop() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[tokio::test]
async fn whole_task_in_one_model_call() {
    let app = FakeMail::new(Duration::from_millis(80));
    let hub = Hub { auto_approve: true, ..Default::default() };
    let r = agent(vec![FULL_PLAN], hub, SkillStore::default()).run("email Ravi the weekly report", &app, stop()).await.unwrap();
    assert!(r.ok, "{}", r.summary);
    assert_eq!(r.model_calls, 1);
    assert_eq!(r.actions, 6);
    assert_eq!(app.sent(), vec!["Weekly report"]);
}

#[tokio::test]
async fn failed_expectation_replans() {
    let app = FakeMail::new(Duration::from_millis(30));
    let hub = Hub { auto_approve: true, ..Default::default() };
    let wrong = "open \"mail\"\nexpect window \"Calendar\"\ndone \"should not get here\"";
    let fix = "done \"inbox is open\"";
    let r = agent(vec![wrong, fix], hub, SkillStore::default()).run("open mail", &app, stop()).await.unwrap();
    assert!(r.ok);
    assert_eq!(r.model_calls, 2);
    assert_eq!(r.summary, "inbox is open");
}

#[tokio::test]
async fn declined_send_stops_and_sends_nothing() {
    let app = FakeMail::new(Duration::from_millis(20));
    let hub = Hub::default();
    let mut events = hub.subscribe();
    let h = hub.clone();
    tokio::spawn(async move {
        while let Ok(e) = events.recv().await {
            if let Event::Approval { id, .. } = e {
                h.answer(&id, "no");
            }
        }
    });
    let r = agent(vec![FULL_PLAN], hub, SkillStore::default()).run("email Ravi", &app, stop()).await.unwrap();
    assert!(!r.ok);
    assert!(app.sent().is_empty());
}

#[tokio::test]
async fn learned_skill_replays_with_new_arguments() {
    let hub = Hub { auto_approve: true, ..Default::default() };
    let app = FakeMail::new(Duration::from_millis(20));
    let r = agent(vec![FULL_PLAN], hub.clone(), SkillStore::default()).run("email Ravi", &app, stop()).await.unwrap();
    let skill = r.recorder.finish(
        "send-email",
        "Send an email",
        &[("to".into(), "ravi@example.com".into()), ("subject".into(), "Weekly report".into())],
    );
    assert!(skill.render().contains("{{subject}}"));

    let app2 = FakeMail::new(Duration::from_millis(20));
    let call = r#"skill "send-email" to="maya@example.com" subject="Q3 numbers"
done "sent""#;
    let r2 = agent(vec![call], hub, SkillStore::from_skills(vec![skill])).run("email Maya the Q3 numbers", &app2, stop()).await.unwrap();
    assert!(r2.ok, "{}", r2.summary);
    assert_eq!(r2.model_calls, 1);
    assert_eq!(app2.sent(), vec!["Q3 numbers"]);
}

#[tokio::test]
async fn missing_element_replans_instead_of_guessing() {
    let app = FakeMail::new(Duration::from_millis(10));
    let hub = Hub { auto_approve: true, ..Default::default() };
    let r = agent(vec!["invoke \"Nonexistent\" button", "done \"gave up\""], hub, SkillStore::default())
        .run("x", &app, stop())
        .await
        .unwrap();
    assert_eq!(r.model_calls, 2);
    assert_eq!(r.actions, 0);
}
