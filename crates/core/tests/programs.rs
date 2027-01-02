//! What a command leaves behind, programs that stay on purpose, and what the agent says about its work.
#![cfg(unix)]

mod common;
use common::*;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use touchdown_core::programs::Programs;
use touchdown_core::{Answer, Event, Mode, Options};
use touchdown_models::fake::Answer as Reply;

fn shell(command: &str) -> Reply {
    Reply::call("shell", json!({"command": command}))
}

fn keep(command: &str) -> Reply {
    Reply::call("shell", json!({"command": command, "keep": true}))
}

fn outside(command: &str) -> Reply {
    Reply::call("shell", json!({"command": command, "keep": true, "outside": true}))
}

/// As in the app.
fn stays(o: &mut Options) {
    o.programs = Some(Arc::new(Programs::default()));
}

fn asked(b: &Bed) -> Vec<String> {
    b.ui.asked.lock().unwrap().iter().map(|q| format!("{} {} {}", q.title, q.detail, q.reason)).collect()
}

fn messages(chat: &Value) -> &Vec<Value> {
    chat["messages"].as_array().unwrap()
}

#[test]
fn a_command_that_leaves_something_behind_says_so() {
    for line in [
        "sleep 41 >/dev/null 2>&1 & echo ok",
        "nohup sleep 41 >/dev/null 2>&1 & echo ok",
        "(sleep 41 >/dev/null 2>&1 &); echo ok",
    ] {
        let b = Bed::script(&[("a.txt", "x")], vec![shell(line), shell("sleep 0.1 & echo ok")]);
        b.agent_with(stays).turn("start it").unwrap();
        let r = b.tool_results();
        assert!(r[0].starts_with("ok\n") && r[0].contains("Touchdown ended"), "{line}: {}", r[0]);
        assert!(r[0].contains("`sleep 41`") && r[0].contains("`keep`"), "{line}: {}", r[0]);
        assert!(!r[0].contains("touchdown-left"), "{}", r[0]);
        assert_eq!(r[1].trim(), "ok", "it ended by itself");
        let events = b.ui.events.lock().unwrap();
        let shown =
            |e: &Event| matches!(e, Event::ToolEnd { summary, .. } if summary.contains("ended what it left"));
        assert_eq!(events.iter().filter(|e| shown(e)).count(), 1);
    }
    // Where nothing can stay, nothing else is promised.
    let b = Bed::script(&[("a.txt", "x")], vec![shell("sleep 41 & echo ok")]);
    b.agent().turn("start it").unwrap();
    let r = b.tool_results();
    assert!(r[0].contains("`sleep 41`") && r[0].contains("name the command"), "{}", r[0]);
    assert!(!r[0].contains("`keep`"), "{}", r[0]);
}

#[test]
fn a_program_stays_open_and_the_agent_can_read_and_stop_it() {
    let mut n = 0;
    let b = Bed::new(&[("a.txt", "x")], move |chat| {
        n += 1;
        let last = messages(chat).last().unwrap()["content"].to_string();
        match n {
            1 => keep("echo listening; sleep 3.4; echo a visitor; sleep 60"),
            2 => Reply::text("It is open."),
            3 => shell("sleep 0.6"),
            4 => {
                let first =
                    messages(chat).iter().find(|m| m["role"] == "tool").unwrap()["content"].to_string();
                let log = first.split("output goes to ").nth(1).unwrap().split(", which").next().unwrap();
                Reply::call("read_file", json!({"path": log}))
            }
            5 => {
                assert!(last.contains("listening") && last.contains("a visitor"), "{last}");
                Reply::call("stop_program", json!({"id": 7}))
            }
            6 => Reply::call("stop_program", json!({"id": 1})),
            _ => Reply::text("done"),
        }
    });
    let mut a = b.agent_with(stays);
    let programs = a.tools.programs.clone().unwrap();
    a.turn("open the app, I want to try it").unwrap();
    let pid = pid_of(&b.tool_results()[0]);
    // After the turn, and after the user stops other work.
    a.tools.cancel.stop();
    std::thread::sleep(Duration::from_millis(400));
    assert!(there(&pid) && programs.list()[0].starts_with("1: echo listening"));
    a.tools.cancel.reset();
    a.turn("what does it say? then close it").unwrap();
    let r = b.tool_results();
    assert!(r[3].contains("no program 7") && r[3].contains("1: echo"), "{}", r[3]);
    assert!(r[4].contains("Program 1 is stopped"), "{}", r[4]);
    gone(&pid);
    assert!(programs.list().is_empty() && asked(&b).is_empty(), "{:?}", asked(&b));
}

#[test]
fn a_program_that_ends_is_reported() {
    let answers = vec![
        keep("echo no display; exit 3"),
        keep("sleep 3.3; echo lost; exit 9"),
        Reply::text("open"),
        Reply::text("I see"),
    ];
    let b = Bed::script(&[("a.txt", "x")], answers);
    let mut a = b.agent_with(stays);
    a.turn("open it").unwrap();
    let r = b.tool_results();
    assert!(r[0].starts_with("Error: It ended at once (exit code 3)"), "{}", r[0]);
    assert!(r[0].contains("no display"), "{}", r[0]);
    let programs = a.tools.programs.clone().unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    let is_news = |e: &Event| matches!(e, Event::Notice(n) if n.contains("ended by itself"));
    while programs.count() > 0 || !b.ui.events.lock().unwrap().iter().any(is_news) {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(20));
    }
    a.turn("why did it close?").unwrap();
    let chats = b.chats();
    let last = messages(chats.last().unwrap()).last().unwrap()["content"].to_string();
    assert!(last.starts_with("\"why did it close?"), "{last}");
    assert!(last.contains("exit code 9") && last.contains("not from the user"), "{last}");
    // What it printed is still there to be read, and is not passed off as our own words.
    let log = last.split("output in ").nth(1).unwrap().split(" to see").next().unwrap();
    assert_eq!(std::fs::read_to_string(log).unwrap(), "lost\n");
}

#[test]
fn a_program_that_stays_needs_the_same_yes_as_any_command() {
    // Outside the sandbox only the user decides, also in Auto mode.
    let line = "echo hi > ../made.txt; sleep 30";
    let b = Bed::script(&[("a.txt", "x")], vec![outside(line), outside(line)]);
    // The last answer is given first.
    *b.ui.answers.lock().unwrap() = vec![Answer::Yes, Answer::No(None)];
    b.agent_with(stays).turn("open it").unwrap();
    let q = asked(&b);
    assert!(q.len() == 2 && q[0].contains("goes on until you stop it; it runs outside the sandbox"), "{q:?}");
    let r = b.tool_results();
    assert!(r[0].contains("said no") && r[1].contains("runs outside the sandbox"), "{r:?}");
    assert!(b.dir.join("made.txt").exists());
    // Not even the user's rule for this command says yes to that, and it gets no secret keys.
    unsafe { std::env::set_var("TD_FAKE_SECRET", "abcdefgh") };
    let line = "echo \"key: $TD_FAKE_SECRET.\"; sleep 30";
    let b = Bed::script(&[("a.txt", "x")], vec![outside(line), outside("sleep 30")]);
    b.agent();
    std::fs::write(b.project.join(".brain/rules.toml"), "allow = ['sleep 30']\n").unwrap();
    *b.ui.answers.lock().unwrap() = vec![Answer::Yes, Answer::Yes];
    b.agent_with(stays).turn("open it").unwrap();
    assert_eq!(asked(&b).len(), 2);
    assert!(b.tool_results()[0].contains("key: ."), "{:?}", b.tool_results());
    // The fixed rules hold too, and nobody is asked.
    let b = Bed::script(&[("a.txt", "x")], vec![outside("sudo -n true")]);
    b.agent_with(stays).turn("open it").unwrap();
    assert!(b.tool_results()[0].contains("never allowed"), "{:?}", b.tool_results());
    assert!(asked(&b).is_empty());
    for (mode, says, questions) in [(Mode::Plan, "Plan mode", 0), (Mode::Ask, "said no", 1)] {
        let b = Bed::script(&[("a.txt", "x")], vec![keep("sleep 30")]);
        let mut a = b.agent_with(|o| {
            stays(o);
            o.mode = mode;
        });
        a.turn("open it").unwrap();
        assert!(b.tool_results()[0].contains(says), "{:?}", b.tool_results());
        assert_eq!((asked(&b).len(), a.tools.programs.as_ref().unwrap().count()), (questions, 0));
    }
}

#[test]
fn inside_the_sandbox_the_agent_hears_what_will_not_work() {
    if !touchdown_core::sandbox::available() {
        return;
    }
    let line = "echo x > .git/made || echo closed; sleep 30";
    let b = Bed::script(&[("a.txt", "x")], vec![keep(line)]);
    b.agent_with(stays).turn("open it").unwrap();
    let r = b.tool_results();
    assert!(r[0].contains("runs in the sandbox") && r[0].contains("Tell the user"), "{r:?}");
    assert!(r[0].contains("closed") && !b.project.join(".git/made").exists(), "{r:?}");
}

#[test]
fn only_a_few_stay_open_and_only_in_the_app() {
    let b = Bed::script(&[("a.txt", "x")], (0..5).map(|i| keep(&format!("sleep 5{i}"))).collect());
    let mut a = b.agent_with(stays);
    a.turn("open five").unwrap();
    let r = b.tool_results();
    assert!(r[3].contains("Program 4 runs") && r[4].contains("that is the limit"), "{}", r[4]);
    assert!(r[4].contains("1: sleep 50"), "{}", r[4]);
    let pids: Vec<String> = r[..4].iter().map(|r| pid_of(r)).collect();
    assert!(pids.iter().all(|p| there(p)));
    // The window closes.
    a.tools.programs.as_ref().unwrap().close();
    pids.iter().for_each(|p| gone(p));
    // `touchdown run`, editors, helpers and the ref all start like this.
    let b = Bed::script(&[("a.txt", "x")], vec![keep("sleep 30")]);
    b.agent().turn("open it").unwrap();
    assert!(b.tool_results()[0].contains("Nothing can stay open here"), "{:?}", b.tool_results());
    let tools = b.chats()[0]["tools"].to_string();
    assert!(!tools.contains("stop_program") && !tools.contains("\"keep\""));
}

#[test]
fn a_silent_model_is_reminded_to_say_what_it_does() {
    let mut answers: Vec<Reply> =
        (0..11).map(|i| Reply::call("read_file", json!({"path": format!("{i}.txt")}))).collect();
    // One word in between, and it counts anew.
    answers[6] = Reply::Calls("Now the list.".into(), vec![("list_files".into(), json!({}))]);
    let b = Bed::script(&[("a.txt", "x")], answers);
    b.agent().turn("look around").unwrap();
    let r = b.tool_results();
    let with: Vec<usize> = (0..r.len()).filter(|i| r[*i].contains("without a word")).collect();
    assert_eq!((r.len(), with), (11, vec![4]));
    // What was sent once stays as it was, so the provider can keep it.
    let chats = b.chats();
    for pair in chats.windows(2) {
        let (old, new) = (messages(&pair[0]), messages(&pair[1]));
        assert_eq!(old[..], new[..old.len()]);
    }
    let rules = messages(&chats[0])[0]["content"].as_str().unwrap();
    assert!(rules.contains("before each new step, write one short line"));
}

#[test]
fn a_message_typed_during_the_work_is_answered_first() {
    let inbox: touchdown_core::ui::Inbox = Default::default();
    let (typed, mut n) = (inbox.clone(), 0);
    let b = Bed::new(&[("a.txt", "x")], move |_| {
        n += 1;
        match n {
            1 => {
                typed.lock().unwrap().extend(["what happened?".to_string(), "hello?".to_string()]);
                Reply::call("list_files", json!({}))
            }
            2 => Reply::Calls("I look for the cause.".into(), vec![("list_files".into(), json!({}))]),
            _ => Reply::text("Found it."),
        }
    });
    let mut a = b.agent();
    a.inbox = inbox;
    a.turn("find the cause").unwrap();
    let chats = b.chats();
    assert_eq!(chats.len(), 3);
    let own = messages(&chats[1]).iter().filter(|m| m["role"] == "user");
    let said: Vec<&str> = own.map(|m| m["content"].as_str().unwrap()).collect();
    // Once, after the last of them, and set apart from the user's own words.
    assert_eq!(said[1], "what happened?");
    assert!(said[2].starts_with("hello?\n\n(Note from Touchdown, not from the user: "), "{}", said[2]);
    assert!(said[2].contains("Answer it first") && !said[0].contains("Answer it first"));
    assert_eq!(*a.tools.request.lock().unwrap(), "find the cause\nwhat happened?\nhello?");
}
