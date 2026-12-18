#![cfg(unix)]

mod support;
use std::{sync::Arc, time::Duration};

use harness_kit::{
    Action, Agent, Client, Decision, Error, Event, Placement, Prompt, Protocol, Result, Session,
    SessionManager, Status, ToolStatus, Turn,
};
use serde_json::json;
use tokio::time::{sleep, timeout};

fn codex() -> Agent {
    support::agent(Protocol::Codex)
}

#[test]
fn scripted_peer() {
    support::serve()
}

async fn text(chat: &Session, prompt: impl Into<Prompt>) -> Result<String> {
    let result = chat.prompt(prompt)?.result().await?;
    assert_eq!(result.status, Status::Completed);
    Ok(result.text.clone())
}

async fn partial(turn: &mut Turn) -> Result<()> {
    let first = turn.next_event().await?;
    assert!(
        matches!(first.as_deref(),Some(Event::TextDelta{text}) if text=="partial"),
        "{first:?}"
    );
    Ok(())
}

#[tokio::test]
async fn route_early_frames_and_ignore_other_turns() -> Result<()> {
    let client = Client::new(codex())?;
    let one = client.session("one", ".")?;
    let two = client.session("two", ".")?;
    let (first, second) = tokio::try_join!(text(&one, "early"), text(&two, "two"))?;
    assert_eq!((first, second), ("early".into(), "two".into()));
    assert_eq!(client.worker_pids().len(), 1);
    assert_ne!(one.reference(), two.reference());
    let reference = one.reference();
    one.release().await?;
    assert_eq!(text(&one, "after").await?, "after");
    assert_eq!(one.reference(), reference);
    client.close().await
}

#[tokio::test]
async fn caller_can_drop_rejoin_and_steer_only_the_current_turn() -> Result<()> {
    let client = Client::new(codex())?;
    let chat = client.session("id", ".")?;
    let mut first = chat.prompt("hold")?;
    let same = client.session("id", ".")?;
    assert!(matches!(same.prompt("duplicate"), Err(Error::Busy)));
    assert_eq!(chat.release().await, Err(Error::Busy));
    partial(&mut first).await?;
    let control = first.control();
    drop(first);
    let mut subscriber = same.active_turn().unwrap();
    assert_eq!(subscriber.id(), control.id());
    control.steer("-more").await?;
    assert!(
        matches!(subscriber.next_event().await?.as_deref(),Some(Event::TextDelta{text}) if text=="-more")
    );
    assert!(subscriber.next_event().await?.is_none());
    assert_eq!(subscriber.result().await?.text, "partial-more");
    assert!(chat.active_turn().is_none());
    let mut next = chat.prompt("hold")?;
    partial(&mut next).await?;
    control.cancel();
    assert_eq!(control.steer("too late").await, Err(Error::Closed));
    assert!(chat.active_turn().is_some());
    next.cancel();
    assert_eq!(next.result().await?.status, Status::Cancelled);
    client.close().await
}

#[tokio::test]
async fn bounded_subscriber_lag_does_not_lose_the_answer() -> Result<()> {
    let mut config = codex();
    config.limits.event_capacity = 4;
    let client = Client::new(config)?;
    let mut turn = client.session("chat", ".")?.prompt("flood")?;
    assert_eq!(turn.result().await?.text, "a".repeat(64));
    assert_eq!(turn.next_event().await, Err(Error::Lagged(60)));
    for _ in 0..4 {
        assert!(turn.next_event().await?.is_some());
    }
    assert!(turn.next_event().await?.is_none());
    client.close().await
}

#[tokio::test]
async fn deadlines_interrupt_and_reap_unresponsive_workers() -> Result<()> {
    let mut config = codex();
    config.limits.turn = Duration::from_millis(350);
    config.limits.cancel = Duration::from_millis(80);
    let client = Client::new(config)?;
    let chat = client.session("chat", ".")?;
    assert_eq!(text(&chat, "first").await?, "first");
    let reference = chat.reference();
    let mut turn = chat.prompt("unresponsive")?;
    partial(&mut turn).await?;
    turn.cancel();
    assert_eq!(turn.result().await, Err(Error::Timeout("cancellation")));
    assert_eq!(client.stats().workers, 0);
    assert_eq!(text(&chat, "again").await?, "again");
    assert_eq!(chat.reference(), reference);
    assert_eq!(text(&chat, "hold").await, Err(Error::Timeout("turn")));
    assert_eq!(client.stats().workers, 0);
    client.close().await
}

#[tokio::test]
async fn protocol_faults_are_bounded_and_never_replayed_automatically() -> Result<()> {
    let mut config = codex();
    // Keep the shared transport budget larger than the entire scripted burst.
    config.limits.frame_bytes = 8192;
    config.limits.output_bytes = 500;
    let client = Client::new(config)?;
    let chat = client.session("chat", ".")?;
    assert_eq!(text(&chat, "first").await?, "first");
    let reference = chat.reference();
    assert!(matches!(text(&chat, "bad").await, Err(Error::Protocol(_))));
    assert_eq!(
        text(&chat, "oversize").await,
        Err(Error::Limit("incoming frame"))
    );
    assert_eq!(text(&chat, "flood").await, Err(Error::Limit("turn output")));
    assert!(matches!(text(&chat, "fail").await, Err(Error::Agent(_))));
    assert_eq!(text(&chat, "ok").await?, "ok");
    assert_eq!(reference, chat.reference());
    client.close().await
}

#[tokio::test]
async fn startup_can_be_timed_out_cancelled_or_abandoned() -> Result<()> {
    let mut agent = codex().env("MODE", "stall");
    agent.limits.startup = Duration::from_millis(200);
    let client = Client::new(agent)?;
    let chat = client.session("one", ".")?;
    let turn = chat.prompt("cancel-me")?;
    turn.cancel();
    assert_eq!(turn.result().await?.status, Status::Cancelled);
    assert!(matches!(text(&chat, "stall").await, Err(Error::Timeout(_))));
    assert!(
        timeout(Duration::from_millis(50), client.start("."))
            .await
            .is_err()
    );
    client.close().await?;
    assert_eq!(client.stats().workers, 0);
    assert_eq!(client.stats().sessions, 0);
    Ok(())
}

#[tokio::test]
async fn shared_crash_settles_all_waiters_and_old_leases_cannot_remove_replacements() -> Result<()>
{
    let client = Client::new(codex())?;
    let a = client.session("a", ".")?;
    let b = client.session("b", ".")?;
    let c = client.session("c", ".")?;
    tokio::try_join!(text(&a, "A"), text(&b, "B"), text(&c, "C"))?;
    let reference = a.reference();
    let mut busy = a.prompt("hold")?;
    partial(&mut busy).await?;
    assert!(matches!(text(&b, "crash").await, Err(Error::Transport(_))));
    assert!(matches!(busy.result().await, Err(Error::Transport(_))));
    assert_eq!(text(&a, "explicit follow-up").await?, "explicit follow-up");
    assert_eq!(a.reference(), reference);
    let pid = client.worker_pids();
    c.release().await?;
    assert_eq!(text(&b, "B2").await?, "B2");
    assert_eq!(client.worker_pids(), pid);
    client.close().await
}

#[tokio::test]
async fn ambiguous_first_turn_and_rejected_resume_never_start_over() -> Result<()> {
    let client = Client::new(codex().scope("account"))?;
    let chat = client.session("one", ".")?;
    assert!(matches!(
        text(&chat, "crash").await,
        Err(Error::Transport(_))
    ));
    assert!(matches!(
        text(&chat, "must not be sent").await,
        Err(Error::ResumeFailed(_))
    ));
    let good = client.session("good", ".")?;
    text(&good, "ok").await?;
    let reference = good.reference().unwrap();
    assert!(matches!(
        client.restore("other", ".", &reference),
        Err(Error::Busy)
    ));
    client.close().await?;
    for mode in ["reject", "switch"] {
        let client = Client::new(codex().scope("account").env("MODE", mode))?;
        let restored = client.restore("key", ".", &reference)?;
        assert!(matches!(
            text(&restored, "must not be sent").await,
            Err(Error::ResumeFailed(_))
        ));
        assert_eq!(restored.reference().as_ref(), Some(&reference));
        client.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn registry_is_scoped_and_stale_handles_stay_closed() -> Result<()> {
    let manager = SessionManager::builder()
        .register("first", codex().scope("account"))
        .register("second", codex().scope("second"))
        .build()?;
    let chat = manager.session("first", "chat", ".")?;
    text(&chat, "ok").await?;
    let saved = chat.reference().unwrap();
    assert!(matches!(
        manager.session("first", "chat", ".."),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        manager.restore("second", "chat", ".", &saved),
        Err(Error::Invalid(_))
    ));
    let mut invalid = saved.clone();
    invalid.scope = "other".into();
    assert!(matches!(
        manager.restore("first", "chat", ".", &invalid),
        Err(Error::Invalid(_))
    ));
    chat.close().await?;
    let new = manager.restore("first", "chat", ".", &saved)?;
    assert!(matches!(chat.prompt("stale"), Err(Error::Closed)));
    chat.close().await?;
    assert_eq!(text(&new, "again").await?, "again");
    manager.close().await?;
    assert!(matches!(
        manager.session("first", "chat", "."),
        Err(Error::Closed)
    ));
    manager.close().await
}

#[tokio::test]
async fn pressure_evicts_idle_workers_and_rejects_excess_active_turns() -> Result<()> {
    let mut agent = codex();
    agent.policy.placement = Placement::PerSession;
    agent.limits.workers = 1;
    agent.limits.sessions = 2;
    let client = Client::new(agent)?;
    let a = client.session("a", ".")?;
    let b = client.session("b", ".")?;
    assert!(matches!(
        client.session("c", "."),
        Err(Error::Limit("sessions"))
    ));
    text(&a, "a").await?;
    let reference = a.reference();
    let mut active = b.prompt("hold")?;
    partial(&mut active).await?;
    assert_eq!(text(&a, "rejected").await, Err(Error::Limit("workers")));
    active.cancel();
    assert_eq!(active.result().await?.status, Status::Cancelled);
    assert_eq!(text(&a, "a2").await?, "a2");
    assert_eq!(a.reference(), reference);
    b.close().await?;
    client.session("c", ".")?;
    client.close().await
}

#[tokio::test]
async fn idle_ttl_and_capacity_do_not_evict_active_turns() -> Result<()> {
    let mut agent = codex();
    agent.policy.max_idle = 1;
    agent.policy.placement = Placement::Pool(2);
    agent.policy.idle_timeout = Some(Duration::from_millis(100));
    let client = Client::new(agent)?;
    let a = client.session("a", ".")?;
    let b = client.session("b", ".")?;
    let c = client.session("c", ".")?;
    let mut busy = a.prompt("hold")?;
    partial(&mut busy).await?;
    text(&b, "b").await?;
    assert_eq!(client.stats().workers, 2);
    text(&c, "c").await?;
    assert_eq!(client.stats().idle, 1);
    timeout(Duration::from_secs(2), async {
        while client.stats().idle != 0 {
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(client.stats().active, 1);
    busy.cancel();
    assert_eq!(busy.result().await?.status, Status::Cancelled);
    client.close().await
}

#[tokio::test]
async fn cancelling_close_future_still_drains_turns_and_retires_handles() -> Result<()> {
    let client = Client::new(codex())?;
    let a = client.session("a", ".")?;
    let mut turn = a.prompt("unresponsive")?;
    partial(&mut turn).await?;
    assert!(
        timeout(Duration::from_millis(10), client.close())
            .await
            .is_err()
    );
    assert!(matches!(a.prompt("new"), Err(Error::Closed)));
    client.close().await?;
    assert_eq!(turn.result().await, Err(Error::Timeout("cancellation")));
    assert_eq!(client.stats().sessions, 0);
    assert_eq!(client.stats().workers, 0);
    Ok(())
}

fn allow(operation: &str, action: Action) -> Prompt {
    Prompt::new(operation).on_request(move |req| async move {
        assert_eq!(req.action, action);
        assert!(!req.description.is_empty());
        Decision::AllowOnce
    })
}

#[tokio::test]
async fn requests_are_scoped_deny_by_default_and_exceptions_are_contained() -> Result<()> {
    let mut config = codex();
    config.limits.request = Duration::from_millis(60);
    let client = Client::new(config)?;
    let chat = client.session("chat", ".")?;
    assert_eq!(text(&chat, "permission").await?, "decline");
    assert_eq!(
        text(&chat, allow("permission", Action::Command)).await?,
        "accept"
    );
    assert_eq!(
        text(&chat, allow("stale", Action::Command)).await?,
        "decline"
    );
    let answer = Prompt::new("question").on_request(|request| async move {
        assert_eq!(request.action, Action::Question);
        Decision::Answer(json!({"q":{"answers":["yes"]}}))
    });
    assert_eq!(
        text(&chat, answer).await?,
        json!({"q":{"answers":["yes"]}}).to_string()
    );
    let timeout = Prompt::new("permission").on_request(|_| std::future::pending());
    assert_eq!(text(&chat, timeout).await?, "decline");
    let panics = Prompt::new("permission").on_request(|_| async { panic!("handler panicked") });
    assert_eq!(text(&chat, panics).await?, "decline");
    let duplicate = Prompt::new("duplicate").on_request(|_| std::future::pending());
    assert!(matches!(
        text(&chat, duplicate).await,
        Err(Error::Protocol(_))
    ));
    client.close().await
}

#[tokio::test]
async fn withdrawn_request_drops_the_host_future_while_turn_continues() -> Result<()> {
    use tokio::sync::Notify;
    struct Pending(Arc<Notify>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.notify_one()
        }
    }
    let client = Client::new(codex())?;
    let released = Arc::new(Notify::new());
    let signal = released.clone();
    let chat = client.session("chat", ".")?;
    let started = Arc::new(Notify::new());
    let ready = started.clone();
    let prompt = Prompt::new("withdraw").on_request(move |_| {
        let pending = Pending(signal.clone());
        let ready = ready.clone();
        async move {
            let _guard = pending;
            ready.notify_one();
            std::future::pending().await
        }
    });
    let mut turn = chat.prompt(prompt)?;
    timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    turn.control().steer("withdraw now").await?;
    assert!(
        matches!(turn.next_event().await?.as_deref(),Some(Event::TextDelta{text}) if text=="withdrawn")
    );
    let withdrawn = timeout(Duration::from_millis(500), released.notified()).await;
    turn.cancel();
    assert_eq!(turn.result().await?.status, Status::Cancelled);
    client.close().await?;
    assert!(withdrawn.is_ok(), "withdrawn permission is still running");
    Ok(())
}

#[tokio::test]
async fn acp_negotiates_models_auth_and_permission_options() -> Result<()> {
    let mut config = support::agent(Protocol::Acp).model("two");
    config.auth_method = Some("test".into());
    let client = Client::new(config)?;
    let chat = client.start(".").await?;
    assert_eq!(text(&chat, "permission").await?, "no");
    assert_eq!(
        text(&chat, allow("permission", Action::FileChange)).await?,
        "once"
    );
    assert_eq!(
        text(&chat, allow("always", Action::FileChange)).await?,
        "no"
    );
    assert_eq!(
        text(&chat, allow("duplicate", Action::FileChange)).await?,
        "cancelled"
    );
    client.close().await?;
    let unknown = Client::new(support::agent(Protocol::Acp).model("unknown"))?;
    assert!(matches!(
        unknown.start(".").await,
        Err(Error::Unsupported(_))
    ));
    unknown.close().await
}

#[tokio::test]
async fn acp_delivers_tools_files_usage_and_ignores_historical_updates() -> Result<()> {
    let client = Client::new(support::agent(Protocol::Acp))?;
    let chat = client.start(".").await?;
    let mut turn = chat.prompt("tool")?;
    let mut events = vec![];
    while let Some(event) = turn.next_event().await? {
        events.push(event)
    }
    assert_eq!(events.len(), 5);
    assert!(
        matches!(events[0].as_ref(),Event::ToolStarted{name,input,..} if name=="Edit" && input["path"]=="file")
    );
    assert!(matches!(events[1].as_ref(),Event::FileChange{new_text,..} if new_text=="new"));
    assert!(matches!(
        events[2].as_ref(),
        Event::ToolFinished {
            status: ToolStatus::Success,
            ..
        }
    ));
    assert!(matches!(events[3].as_ref(),Event::TextDelta{text} if text=="done"));
    let result = turn.result().await?;
    assert_eq!(result.usage.unwrap().output_tokens, 20);
    assert_eq!(
        turn.control().steer("unsupported").await,
        Err(Error::Unsupported("steering"))
    );
    chat.release().await?;
    assert_eq!(text(&chat, "new").await?, "new");
    assert_eq!(chat.reference(), result.reference);
    client.close().await
}

#[tokio::test]
async fn nonresumable_acp_workers_never_forge_a_reference() -> Result<()> {
    let mut config = support::agent(Protocol::Acp).env("MODE", "ephemeral");
    config.limits.frame_bytes = 2048;
    let client = Client::new(config)?;
    let chat = client.session("chat", ".")?;
    text(&chat, "a").await?;
    assert_eq!(
        text(&chat, "\n".repeat(1500) + "a").await,
        Err(Error::Limit("outgoing frame"))
    );
    text(&chat, "b").await?;
    assert_eq!(chat.reference(), None);
    chat.release().await?;
    assert!(matches!(
        text(&chat, "c").await,
        Err(Error::ResumeFailed(_))
    ));
    client.close().await
}

#[tokio::test]
async fn claude_checks_session_id_and_merges_partial_snapshots() -> Result<()> {
    let client = Client::new(support::agent(Protocol::ClaudeCode))?;
    let chat = client.start(".").await?;
    assert_eq!(text(&chat, "hello").await?, "partial");
    assert_eq!(text(&chat, "permission").await?, "deny");
    assert_eq!(
        text(&chat, allow("permission", Action::Command)).await?,
        "allow"
    );
    assert!(matches!(
        text(&chat, "wrong").await,
        Err(Error::Protocol(_))
    ));
    client.close().await
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn child_holding_stdout_cannot_mask_a_worker_crash() -> Result<()> {
    let client = Client::new(codex())?;
    let chat = client.session("chat", ".")?;
    let result = timeout(Duration::from_secs(2), text(&chat, "descendant")).await;
    client.close().await?;
    assert!(matches!(result, Ok(Err(Error::Transport(_)))), "{result:?}");
    Ok(())
}

#[test]
fn invalid_configurations_are_rejected_before_worker_launch() {
    let mut agent = Agent::claude_code();
    agent.policy.placement = Placement::Shared;
    assert!(matches!(Client::new(agent), Err(Error::Invalid(_))));
    let mut agent = Agent::codex();
    agent.policy.placement = Placement::Pool(0);
    assert!(matches!(Client::new(agent), Err(Error::Invalid(_))));
    let mut agent = Agent::opencode();
    agent.limits.event_capacity = 0;
    assert!(matches!(Client::new(agent), Err(Error::Invalid(_))));
    assert!(matches!(
        Client::new(Agent::acp("../agent")),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        SessionManager::builder()
            .register("alias", codex())
            .register("alias", codex())
            .build(),
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn local_overflow_and_deadline_do_not_tear_down_a_healthy_peer() -> Result<()> {
    let mut config = codex();
    config.limits.output_bytes = 500;
    // Keep the shared transport budget larger than the entire scripted burst.
    config.limits.frame_bytes = 8192;
    config.limits.turn = Duration::from_millis(250);
    let client = Client::new(config)?;
    let a = client.session("a", ".")?;
    let b = client.session("b", ".")?;
    tokio::try_join!(text(&a, "a"), text(&b, "b"))?;
    let pids = client.worker_pids();
    let mut peer = b.prompt("hold")?;
    partial(&mut peer).await?;
    assert_eq!(text(&a, "flood").await, Err(Error::Limit("turn output")));
    assert_eq!(
        text(&a, "\n".repeat(6000) + "a").await,
        Err(Error::Limit("outgoing frame"))
    );
    peer.control().steer("-more").await?;
    assert_eq!(peer.result().await?.text, "partial-more");
    assert_eq!(text(&a, "hold").await, Err(Error::Timeout("turn")));
    assert_eq!(text(&b, "b2").await?, "b2");
    assert_eq!(client.worker_pids(), pids);
    client.close().await
}

#[tokio::test]
async fn questions_require_answers_instead_of_tool_approval() -> Result<()> {
    for (proto, query, deny, answers) in [
        (
            Protocol::ClaudeCode,
            "question",
            "deny",
            json!({"Color?":"green"}),
        ),
        (Protocol::Acp, "form", "decline", json!({"color":"green"})),
    ] {
        let client = Client::new(support::agent(proto))?;
        let chat = client.start(".").await?;
        assert_eq!(text(&chat, allow(query, Action::Question)).await?, deny);
        let prompt = Prompt::new(query).on_request(move |req| {
            let answers = answers.clone();
            async move {
                assert_eq!(req.action, Action::Question);
                Decision::Answer(answers)
            }
        });
        assert_eq!(text(&chat, prompt).await?, "green");
        client.close().await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sessions_reuse_one_worker_without_cross_talk() -> Result<()> {
    let client = Client::new(codex())?;
    let mut tasks = tokio::task::JoinSet::new();
    for id in 0..24 {
        let session = client.session(id.to_string(), ".")?;
        tasks.spawn(async move {
            for n in 0..12 {
                let message = format!("{id}/{n}");
                assert_eq!(text(&session, message.clone()).await?, message);
            }
            Ok::<_, Error>(())
        });
    }
    while let Some(task) = tasks.join_next().await {
        task.unwrap()?
    }
    assert_eq!(client.stats().idle, 24);
    assert_eq!(client.stats().workers, 1);
    let (a, b) = tokio::join!(client.close(), client.close());
    a?;
    b?;
    assert_eq!(client.stats().workers, 0);
    Ok(())
}

#[tokio::test]
async fn workspace_and_per_turn_policies_scope_lifetimes() -> Result<()> {
    let mut config = codex();
    config.policy.placement = Placement::PerWorkspace;
    let client = Client::new(config)?;
    let a = client.session("a", ".")?;
    let b = client.session("b", "./src/..")?;
    let c = client.session("c", "./src")?;
    tokio::try_join!(text(&a, "a"), text(&b, "b"), text(&c, "c"))?;
    assert_eq!(client.stats().workers, 2);
    b.close().await?;
    assert_eq!(client.stats().workers, 2);
    a.close().await?;
    assert_eq!(client.stats().workers, 1);
    client.close().await?;

    let mut config = codex();
    config.policy.max_idle = 0;
    let client = Client::new(config)?;
    let chat = client.session("per-turn", ".")?;
    text(&chat, "one").await?;
    let saved = chat.reference().unwrap();
    text(&chat, "two").await?;
    chat.release().await?;
    assert_eq!(chat.reference(), Some(saved));
    assert_eq!(client.stats().workers, 0);
    client.close().await
}

#[tokio::test]
async fn acp_model_selection_is_scoped_and_survives_idle_eviction() -> Result<()> {
    for mode in ["options", "legacy"] {
        let client = Client::new(support::agent(Protocol::Acp).env("MODE", mode))?;
        let chat = client.start(".").await?;
        let models = chat.models().unwrap();
        assert_eq!(models.current, "one");
        assert_eq!(models.available[1].id, "two");
        assert_eq!(models.available[1].name, "Second");
        assert!(matches!(
            chat.select_model("absent").await,
            Err(Error::Unsupported(_))
        ));
        chat.select_model("two").await?;
        assert!(chat.reference().is_none());
        assert_eq!(chat.models().unwrap().current, "two");
        let turn = chat.prompt("model")?;
        assert_eq!(chat.select_model("one").await, Err(Error::Busy));
        assert_eq!(turn.result().await?.text, "two");
        let saved = chat.reference();
        chat.release().await?;
        assert!(chat.models().is_none());
        assert_eq!(text(&chat, "model").await?, "two");
        assert_eq!(chat.reference(), saved);
        assert_eq!(text(&chat, "change_model").await?, "one");
        assert_eq!(chat.models().unwrap().current, "one");
        client.close().await?;
    }
    let client = Client::new(support::agent(Protocol::Acp).env("MODE", "mismatch"))?;
    let chat = client.session("x", ".")?;
    assert!(matches!(
        chat.select_model("two").await,
        Err(Error::Protocol(_))
    ));
    assert!(chat.reference().is_none());
    client.close().await
}

#[tokio::test]
async fn a_closed_thread_does_not_poison_its_shared_worker() -> Result<()> {
    let client = Client::new(codex())?;
    let a = client.session("a", ".")?;
    let b = client.session("b", ".")?;
    tokio::try_join!(text(&a, "a"), text(&b, "b"))?;
    let reference = a.reference();
    let pids = client.worker_pids();
    for close in ["closed-before-start", "closed-late"] {
        let mut peer = b.prompt("hold")?;
        partial(&mut peer).await?;
        let result = timeout(Duration::from_secs(2), text(&a, close))
            .await
            .unwrap();
        assert!(matches!(result, Err(Error::Transport(_))));
        peer.control().steer("-more").await?;
        assert_eq!(peer.result().await?.text, "partial-more");
        text(&a, "new turn").await?;
        assert_eq!(a.reference(), reference);
        assert_eq!(client.worker_pids(), pids);
    }
    client.close().await
}

#[tokio::test]
async fn unconfirmed_unsubscribe_is_bounded_and_never_claims_success() -> Result<()> {
    let mut config = codex().env("MODE", "no-close");
    config.limits.shutdown = Duration::from_millis(120);
    let client = Client::new(config)?;
    let a = client.session("a", ".")?;
    let b = client.session("b", ".")?;
    tokio::try_join!(text(&a, "a"), text(&b, "b"))?;
    let failure = Err(Error::Timeout("session release"));
    assert_eq!(a.release().await, failure);
    assert_eq!(text(&b, "still running").await?, "still running");
    assert_eq!(a.close().await, failure);
    client.close().await?;
    assert_eq!(client.stats().workers, 0);
    Ok(())
}

#[tokio::test]
async fn launch_failures_return_the_process_budget() -> Result<()> {
    let mut config = Agent::codex().executable("/no/such/harness-kit-agent");
    config.limits.workers = 1;
    let client = Client::new(config)?;
    let chat = client.session("chat", ".")?;
    for _ in 0..3 {
        assert!(matches!(
            text(&chat, "never sent").await,
            Err(Error::Transport(_))
        ));
        assert_eq!(client.stats().workers, 0);
        assert_eq!(client.stats().active, 0);
        assert_eq!(chat.reference(), None);
    }
    client.close().await
}
