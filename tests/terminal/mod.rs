//! The conversation in a real terminal: what the user sees, from the keys they press.

use std::{
    io::{Read, Write},
    num::NonZero,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::json;

use super::{NoKeys, Place, Provider, calls, says};

struct Terminal {
    screen: Arc<Mutex<vt100::Parser>>,
    keys: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Box<dyn Child + Send + Sync>,
    window: Box<dyn MasterPty + Send>,
}

fn cells(count: u16) -> NonZero<u16> {
    NonZero::new(count).unwrap()
}

fn size(rows: u16, cols: u16) -> PtySize {
    PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }
}

impl Terminal {
    fn open(place: &Place, arguments: &[&str]) -> Self {
        Self::open_as(place, &place.nunc(), arguments)
    }

    fn open_as(place: &Place, command: &std::process::Command, arguments: &[&str]) -> Self {
        let pair = native_pty_system().openpty(size(40, 90)).unwrap();
        let mut nunc = CommandBuilder::new(env!("CARGO_BIN_EXE_nunc"));
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => nunc.env(name, value),
                None => nunc.env_remove(name),
            }
        }
        nunc.env_remove("NO_COLOR");
        nunc.args(arguments);
        nunc.cwd(&place.work);
        let child = pair.slave.spawn_command(nunc).unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(cells(40), cells(90), 1000)));
        let keys = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
        let mut output = pair.master.try_clone_reader().unwrap();
        let (drawn, answers) = (screen.clone(), keys.clone());
        std::thread::spawn(move || {
            let mut bytes = [0; 8192];
            while let Ok(count) = output.read(&mut bytes)
                && count > 0
            {
                // Windows asks where the cursor is before it begins.
                if bytes[..count].windows(4).any(|it| it == b"\x1b[6n") {
                    let _ = answers.lock().unwrap().write_all(b"\x1b[1;1R");
                }
                drawn.lock().unwrap().process(&bytes[..count]);
            }
        });
        Self { screen, keys, child, window: pair.master }
    }

    fn press(&self, keys: &str) {
        // Slower than a paste.
        std::thread::sleep(Duration::from_millis(60));
        let mut to = self.keys.lock().unwrap();
        to.write_all(keys.as_bytes()).unwrap();
        to.flush().unwrap();
    }

    fn shown(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    fn until(&self, what: &str, is: impl Fn(&str) -> bool) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let shown = self.shown();
            if is(&shown) {
                return shown;
            }
            assert!(Instant::now() < end, "never seen: {what}\n{shown}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait(&self, text: &str) -> String {
        self.until(text, |shown| shown.contains(text))
    }

    fn leaves(&mut self) -> u32 {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.exit_code();
            }
            assert!(Instant::now() < end, "still there\n{}", self.shown());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn a_conversation_is_shown_in_a_terminal() {
    let edit = json!({ "path": "a.py", "old_text": "return a - b", "new_text": "return a + b" });
    let plan = json!({ "steps": [{ "step": "Look", "status": "completed" },
        { "step": "Correct it", "status": "in_progress" }] });
    let provider = Provider::new(vec![
        calls(&[("read_file", json!({ "path": "a.py" })), ("update_plan", plan)]),
        calls(&[("edit_file", edit)]),
        calls(&[("terminal", json!({ "command": "echo fine; exit 3", "shell": "powershell" }))]),
        says("It was **wrong**.\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- done in `a.py`"),
        says("Good."),
    ]);
    let place = Place::new("model = 'p/small'\nsuggestions = false", &provider);
    std::fs::write(place.work.join("a.py"), "def add(a, b):\n    return a - b\n").unwrap();
    let mut terminal = Terminal::open(&place, &["--effort", "high"]);
    let shown = terminal.wait("● ask · Small");
    assert!(
        shown.contains("Small · high effort") && shown.contains("What do you want to do?"),
        "{shown}"
    );

    // A key that joins two others, as on a French keyboard, and a row more.
    terminal.press("Corrige l'été");
    terminal.press("\n");
    terminal.press("vite");
    terminal.wait("│   vite");
    terminal.press("\r");
    let shown = terminal.wait("a Allow all edits in this session");
    assert!(shown.contains("▌ Corrige l'été") && shown.contains("▌ vite"), "{shown}");
    assert!(shown.contains("? Edit a.py") && shown.contains("2 − return a - b"), "{shown}");
    // Too early to be an answer.
    terminal.press("y");
    std::thread::sleep(Duration::from_millis(900));
    assert!(terminal.shown().contains("y Allow"));
    assert!(std::fs::read_to_string(place.work.join("a.py")).unwrap().contains("a - b"));
    terminal.press("y");
    terminal.wait("? echo fine; exit 3");
    std::thread::sleep(Duration::from_millis(900));
    terminal.press("y");
    let shown = terminal.wait("• done in a.py");
    assert!(shown.contains("● Read a.py") && shown.contains("✓ Done"), "{shown}");
    assert!(shown.contains("✗ Failed") && shown.contains("exit code 3"), "{shown}");
    assert!(shown.contains("It was wrong.") && shown.contains("a │ b"), "{shown}");
    assert!(std::fs::read_to_string(place.work.join("a.py")).unwrap().contains("a + b"));
    terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));

    // The rows of a paste are one message, and the window can change.
    terminal.press("one\rtwo");
    terminal.wait("│   two");
    terminal.window.resize(size(40, 60)).unwrap();
    terminal.screen.lock().unwrap().screen_mut().set_size(cells(40), cells(60));
    std::thread::sleep(Duration::from_millis(300));
    terminal.press("\r");
    let shown = terminal.wait("Good.");
    assert_eq!(shown.matches('╭').count(), 1, "{shown}");
    terminal.press("/exit");
    terminal.press("\r");
    assert_eq!(terminal.leaves(), 0);
    assert!(!terminal.shown().contains('╭'));
}

#[test]
fn a_work_is_joined_then_stopped() {
    let provider = Provider::new(vec![
        calls(&[("terminal", json!({ "command": "Start-Sleep 2", "shell": "powershell" }))]),
        (200, None),
        says("Again."),
    ]);
    let place = Place::new("model = 'p/small'\nmode = 'auto'\nsuggestions = false", &provider);
    let mut terminal = Terminal::open(&place, &["--mode", "ask"]);
    terminal.wait("● ask · Small");
    // Written before it is known where it goes.
    terminal.press("go");
    terminal.press("\r");
    terminal.wait("y Allow");
    std::thread::sleep(Duration::from_millis(900));
    terminal.press("o");
    terminal.wait("● Run Start-Sleep 2");
    terminal.press("faster");
    terminal.press("\r");
    terminal.wait("▌ faster");
    terminal.press("/status");
    terminal.press("\r");
    terminal.wait("then: /status");
    terminal.wait("Well");
    terminal.press("\x1b");
    terminal.wait("■ Stopped");
    // It was kept for the end.
    terminal.wait("▌ /status");
    terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));
    // What was sent before comes back.
    terminal.press("\x1b[A");
    terminal.press("\x1b[A");
    terminal.press("\x1b[A");
    terminal.wait("› go");
    terminal.press("\r");
    terminal.wait("Again.");
    let asked = provider.asked.lock().unwrap();
    assert!(asked[1].1["messages"].to_string().contains("faster"));
    drop(asked);
    terminal.press("\x03");
    terminal.wait("Ctrl+C again to leave");
    terminal.press("\x03");
    assert_eq!(terminal.leaves(), 0);
}

#[test]
fn a_terminal_says_what_is_missing() {
    let provider = Provider::new(Vec::new());
    let place = Place::new("", &provider);
    // Without a model, the list opens at once, and the choice serves the next time.
    let terminal = Terminal::open(&place, &[]);
    let shown = terminal.wait("type to search");
    assert!(shown.contains("Choose a model to begin") && !shown.contains("No model"), "{shown}");
    terminal.press("eyes");
    terminal.wait("› Eyes");
    terminal.press("\r");
    terminal.wait("It is kept for the next conversations");
    // Another one is for this conversation only.
    terminal.press("/model small");
    terminal.press("\r");
    terminal.wait("› Small");
    terminal.press("\r");
    terminal.wait("● Model: Small");
    drop(terminal);
    let terminal = Terminal::open(&place, &[]);
    terminal.wait("● ask · Eyes");
    drop(terminal);
    let terminal = Terminal::open(&place, &["--model", "p/none"]);
    terminal.wait("! The model p/none is not offered");
    drop(terminal);
    std::fs::write(place.top.join("home/config.toml"), "modle = 1").unwrap();
    let mut terminal = Terminal::open(&place, &[]);
    terminal.wait("modle");
    assert_eq!(terminal.leaves(), 1);
}

#[test]
fn what_is_offered_is_chosen_with_the_keys() {
    let provider = Provider::new(vec![says("Seen."), says("Yes.")]);
    let place = Place::new("model = 'p/small'\nsuggestions = false", &provider);
    std::fs::create_dir(place.work.join("my notes")).unwrap();
    std::fs::write(place.work.join("alpha.txt"), "x").unwrap();
    std::fs::write(place.work.join("my notes/beta.txt"), "x").unwrap();
    let terminal = Terminal::open(&place, &[]);
    terminal.wait("● ask · Small");

    // Escape closes what is offered, and leaves the message.
    terminal.press("/");
    let shown = terminal.wait("› /compact");
    assert!(shown.contains("/init"), "{shown}");
    terminal.press("\x1b");
    terminal.until("no menu", |shown| !shown.contains("/compact"));
    terminal.press("\x7f");
    terminal.press("/eff");
    terminal.wait("› /effort");
    terminal.press("\r");
    terminal.wait("type to search");
    terminal.press("high");
    terminal.wait("› high");
    terminal.press("\r");
    terminal.wait("● Effort: high");

    terminal.press("/settings");
    terminal.press("\r");
    terminal.wait("Settings of this conversation");
    terminal.press("helpers");
    terminal.wait("› Helpers");
    terminal.press("\r");
    terminal.wait("● Helpers: off");

    terminal.press("/mode");
    terminal.wait("Choose what is done");
    terminal.press("\t");
    terminal.until("a command that is taken", |shown| !shown.contains("Choose what is done"));
    terminal.press("\r");
    terminal.wait("Enter chooses");
    terminal.press("\x1b[A");
    terminal.press("\x1b");
    terminal.wait("● ask · Small");

    terminal.press("see @alp");
    terminal.wait("› alpha.txt");
    terminal.press("\t");
    terminal.wait("› see @alpha.txt");
    terminal.press("and @");
    terminal.wait("› alpha.txt");
    terminal.press("\x1b[B");
    terminal.wait("› my notes/beta.txt");
    terminal.press("\r");
    terminal.wait("@\"my notes/beta.txt\"");
    terminal.press("\r");
    terminal.wait("Seen.");
    let asked = provider.asked()[0]["messages"].to_string();
    assert!(asked.contains("alpha.txt]") && asked.contains("beta.txt]"), "{asked}");
    assert_eq!(provider.asked()[0]["reasoning_effort"], "high");

    // Another conversation keeps the model and the effort.
    terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));
    terminal.press("/new");
    terminal.press("\r");
    terminal.until("another welcome", |shown| shown.matches("commands   @ files").count() == 2);
    terminal.press("again");
    terminal.press("\r");
    terminal.wait("Yes.");
    let asked = provider.asked();
    assert!(!asked[1]["messages"].to_string().contains("alpha.txt]"));
    assert_eq!(asked[1]["reasoning_effort"], "high");
}

#[test]
fn a_question_is_answered_and_a_conversation_goes_on() {
    let red = json!({ "label": "Red", "description": "Warm" });
    let questions = json!({ "questions": [
        { "question": "Colour?", "choices": [red, "Blue"] },
        { "question": "Sizes?", "choices": ["S", "M", "L"], "several": true }] });
    let provider = Provider::new(vec![
        calls(&[("ask_user", questions.clone())]),
        says("A red one."),
        says("Now in blue\nAnd a hat\n"),
        says("Blue it is."),
        says("---"),
        calls(&[("ask_user", questions)]),
        says("As I like."),
        says("---"),
    ]);
    let place = Place::new("model = 'p/small'", &provider);
    let mut terminal = Terminal::open(&place, &[]);
    terminal.wait("● ask · Small");
    terminal.press("shirt");
    terminal.press("\r");
    let shown = terminal.wait("› Red");
    assert!(shown.contains("Warm") && !shown.contains('╭'), "{shown}");
    // Too early to be an answer.
    terminal.press("2");
    std::thread::sleep(Duration::from_millis(900));
    terminal.press("1");
    terminal.wait("Space ticks");
    terminal.press(" ");
    terminal.press("\x1b[B");
    terminal.press("\x1b[B");
    terminal.press(" ");
    terminal.press("wide");
    terminal.press("\r");
    let shown = terminal.wait("A red one.");
    assert!(shown.contains("? Colour?") && shown.contains("S, L, wide"), "{shown}");
    assert!(!shown.contains("● Colour?"), "{shown}");
    let asked = provider.asked()[1]["messages"].to_string();
    assert!(asked.contains("-> Red") && asked.contains("-> S; L") && asked.contains("wide"));

    // What was guessed is taken with Tab.
    let shown = terminal.wait("Now in blue  (Tab)");
    assert!(shown.contains("And a hat"), "{shown}");
    terminal.press("\t");
    terminal.wait("│ › Now in blue ");
    terminal.press("\t");
    terminal.wait("│ › And a hat");
    terminal.press("\t");
    terminal.press("\r");
    terminal.wait("▌ Now in blue");
    terminal.wait("Blue it is.");
    terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));
    terminal.press("/exit");
    terminal.press("\r");
    assert_eq!(terminal.leaves(), 0);
    let shown = terminal.wait("To go on: nunc --session ");
    let session = shown.split("--session ").nth(1).unwrap()[..36].to_string();

    let terminal = Terminal::open(&place, &["--continue"]);
    let shown = terminal.wait("Blue it is.");
    assert!(shown.contains("▌ shirt") && shown.contains("A red one."), "{shown}");
    terminal.wait("● ask · Small");
    drop(terminal);

    let mut terminal = Terminal::open(&place, &[]);
    terminal.wait("● ask · Small");
    terminal.press("/resume");
    terminal.press("\r");
    terminal.wait("› shirt");
    terminal.wait("just now");
    terminal.press("\r");
    terminal.wait("Blue it is.");
    // Without an answer, the model goes on alone.
    terminal.press("more");
    terminal.press("\r");
    terminal.wait("Enter or a number answers");
    std::thread::sleep(Duration::from_millis(900));
    terminal.press("\x1b");
    terminal.wait("As I like.");
    let asked = provider.asked();
    let last = asked.iter().rev().find(|it| it.to_string().contains("did not answer")).unwrap();
    assert!(last["messages"].to_string().contains("A red one."));
    terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));
    terminal.press("/exit");
    terminal.press("\r");
    terminal.leaves();
    terminal.wait(&session);

    let mut terminal = Terminal::open(&place, &["--session", "none"]);
    terminal.wait("unknown session");
    assert_eq!(terminal.leaves(), 1);
}

#[test]
fn a_key_is_given_tried_and_forgotten_in_a_list() {
    let provider = Provider::new(vec![]);
    let own = "[[provider]]\nid = 'q'\nname = 'Q'\nmodels = 'ADDRESS/locked'\n\
        chat = 'ADDRESS/chat'\nkey_env = 'TEST_NUNC_KEY'";
    let place = Place::new(own, &provider);
    let none = NoKeys(&place);
    let mut terminal = Terminal::open_as(&place, &none.nunc(), &["login"]);
    let shown = terminal.wait("Providers of models");
    assert!(shown.contains("› OpenCode Go, OpenCode"), "{shown}");
    assert!(shown.contains("OpenRouter") && shown.contains("Anthropic"), "{shown}");
    terminal.press("ollama");
    terminal.wait("not running");
    terminal.press("\x7f\x7f\x7f\x7f\x7f\x7f");
    terminal.press("q, p");
    terminal.wait("› Q, P");
    terminal.press("\r");
    terminal.wait("› Give a key");
    terminal.press("\r");
    terminal.wait("Key of Q, P");
    terminal.press("mistaken");
    terminal.wait("› ••••••••");
    terminal.press("\r");
    terminal.wait("refuses this key (401)");
    terminal.press("\r");
    terminal.wait("Key of Q, P");
    terminal.press("sesame");
    terminal.press("\r");
    let shown = terminal.wait("● Q, P: the key works");
    assert!(!shown.contains("sesame") && !shown.contains("mistaken"), "{shown}");
    let shown = terminal.wait("its key is kept");
    assert!(shown.contains("› Q, P ✓"), "{shown}");
    terminal.press("\r");
    terminal.wait("› Change the key");
    terminal.press("\x1b[B");
    terminal.wait("› Forget the key");
    terminal.press("\r");
    terminal.wait("The key of Q, P is forgotten");
    terminal.until("no key", |shown| !shown.contains("its key is kept"));
    terminal.press("\x1b");
    assert_eq!(terminal.leaves(), 0);
    assert!(!none.does(&["logout", "q"], "").0);
}

#[test]
fn a_service_is_added_in_a_conversation() {
    let provider = Provider::new(vec![says("Hello.")]);
    let ollama = Provider::new(vec![]);
    let place = Place::new("suggestions = false", &provider);
    let none = NoKeys(&place);
    let mut nunc = none.nunc();
    nunc.env("OLLAMA_HOST", ollama.address.trim_start_matches("http://"));
    let mut terminal = Terminal::open_as(&place, &nunc, &[]);
    terminal.wait("type to search");
    terminal.press("\x1b");
    terminal.until("no list", |shown| !shown.contains("type to search"));
    terminal.press("/login");
    terminal.press("\r");
    terminal.wait("on this computer, 1 model");
    terminal.press("another");
    terminal.wait("› Another service");
    terminal.press("\r");
    terminal.wait("Address of the service");
    terminal.press(&format!("{}/locked/models", provider.address));
    terminal.press("\r");
    terminal.wait("This service wants a key");
    terminal.press("sesame");
    terminal.press("\r");
    terminal.wait("2 models found");
    terminal.press("\x15");
    terminal.press("My house");
    terminal.press("\r");
    terminal.wait("My house is added");
    // There was no model: one is chosen at once.
    terminal.wait("type to search");
    terminal.press("my-house/small");
    terminal.wait("› Small");
    terminal.press("\r");
    terminal.wait("● Model: Small");
    terminal.press("go");
    terminal.press("\r");
    let shown = terminal.wait("Hello.");
    assert!(!shown.contains("sesame"), "{shown}");
    let asked = provider.asked.lock().unwrap()[0].0.clone();
    assert!(asked.starts_with("post /locked/chat/completions"), "{asked}");
    assert!(asked.contains("bearer sesame"), "{asked}");
    let config = std::fs::read_to_string(place.top.join("home/config.toml")).unwrap();
    // Not the variable of another provider, whatever the name.
    assert!(config.contains("key_env = \"NUNC_MY_HOUSE_KEY\""), "{config}");
    assert!(config.contains("id = \"my-house\"") && !config.contains("sesame"), "{config}");
    terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));
    terminal.press("/login my house");
    terminal.press("\r");
    terminal.wait("› Change the key");
    terminal.press("remove");
    terminal.wait("› Remove My house");
    terminal.press("\r");
    terminal.wait("My house is removed");
    let config = std::fs::read_to_string(place.top.join("home/config.toml")).unwrap();
    assert!(!config.contains("my-house/") && !config.contains("\nmodel = "), "{config}");
    assert!(!config.contains("my-house") && config.contains("id = 'p'"), "{config}");
    // Its key went with it.
    assert!(!none.does(&["logout", "my-house"], "").0);
    // The model in use went as well: another one is offered at once.
    terminal.wait("› Choose a model");
    terminal.press("\x1b");
    terminal.wait("What do you want to do?");
    terminal.press("/exit");
    terminal.press("\r");
    assert_eq!(terminal.leaves(), 0);
}

#[test]
fn a_conversation_is_named_and_goes_back_before_a_message() {
    let answers = vec![says("One."), says("Two."), says("Three.")];
    let provider = Provider::new(answers);
    let place = Place::new("model = 'p/small'\nsuggestions = false", &provider);
    let mut terminal = Terminal::open(&place, &[]);
    terminal.wait("● ask · Small");
    terminal.press("/copy\r");
    terminal.wait("There is no answer to copy yet");
    terminal.press("/rewind\r");
    terminal.wait("There is no message to go back to yet");
    for (typed, answer) in [("first words", "One."), ("second words", "Two.")] {
        terminal.press(typed);
        terminal.press("\r");
        terminal.wait(answer);
        terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));
    }
    terminal.press("/rename");
    terminal.press("\r");
    terminal.wait("Write the name after it");
    terminal.press("/rename My work");
    terminal.press("\r");
    terminal.wait("This conversation is called My work");
    terminal.press("/cost");
    terminal.press("\r");
    terminal.wait("p/small");

    terminal.press("/rewind");
    terminal.press("\r");
    terminal.wait("Go back before this message");
    terminal.press("second");
    terminal.wait("› second words");
    terminal.press("\r");
    terminal.wait("↺ Back before: second words");
    // It can be written again before it is sent.
    terminal.press(" again");
    terminal.wait("› second words again");
    terminal.press("\r");
    terminal.wait("Three.");
    let asked = provider.asked.lock().unwrap()[2].1.to_string();
    assert!(asked.contains("first words") && asked.contains("second words again"), "{asked}");
    assert!(!asked.contains("Two."), "{asked}");
    terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));
    // The one that was left is still there.
    terminal.press("/clear");
    terminal.press("\r");
    terminal.until("a new one", |shown| shown.matches("0.1.0").count() > 1);
    terminal.press("/resume");
    terminal.press("\r");
    let shown = terminal.wait("Earlier conversations");
    assert_eq!(shown.matches("My work").count(), 2, "{shown}");
    terminal.press("\x1b");
    terminal.until("no list", |shown| !shown.contains("Earlier conversations"));
    terminal.press("/quit");
    terminal.press("\r");
    assert_eq!(terminal.leaves(), 0);
}

#[test]
fn what_is_not_committed_is_shown() {
    let provider = Provider::new(Vec::new());
    let place = Place::new("model = 'p/small'", &provider);
    let git = |arguments: &[&str]| {
        let mut git = std::process::Command::new("git");
        git.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(arguments);
        assert!(git.current_dir(&place.work).output().unwrap().status.success(), "{arguments:?}");
    };
    let write = |name: &str, text: &str| std::fs::write(place.work.join(name), text).unwrap();
    let terminal = Terminal::open(&place, &[]);
    terminal.wait("● ask · Small");
    let diff = |wanted: &str| {
        terminal.press("/diff");
        terminal.press("\r");
        terminal.wait(wanted)
    };
    diff("this folder is not under Git");
    git(&["init", "-q"]);
    write("a.txt", "old\n");
    write(".env", "KEY=one\n");
    diff("+ a.txt");
    git(&["add", "."]);
    write("b.txt", "more\n");
    // Ready to be saved, but not saved yet: still new.
    let shown = diff("+ b.txt");
    assert_eq!(shown.matches("+ a.txt").count(), 2, "{shown}");
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "x"]);
    diff("Everything is committed");
    write(".env", "KEY=sesame\n");
    let shown = diff("1 changed file that may hold keys");
    assert!(!shown.contains("sesame"), "{shown}");
    write("a.txt", "new\n");
    let shown = diff("+ new");
    assert!(shown.contains("- old") && !shown.contains("sesame"), "{shown}");
    assert!(provider.asked.lock().unwrap().is_empty());
}

#[test]
fn a_copy_keeps_the_settings_and_a_lost_conversation_changes_nothing() {
    let answers = vec![says("One."), says("Two."), says("Three.")];
    let provider = Provider::new(answers);
    let place = Place::new("model = 'p/small'\nsuggestions = false", &provider);
    let mut terminal = Terminal::open(&place, &[]);
    terminal.wait("● ask · Small");
    for (typed, answer) in [("first words", "One."), ("second words", "Two.")] {
        terminal.press(typed);
        terminal.press("\r");
        terminal.wait(answer);
        terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));
    }
    terminal.press("/model eyes");
    terminal.press("\r");
    terminal.wait("› Eyes");
    terminal.press("\r");
    terminal.wait("● Model: Eyes");
    terminal.press("/rewind");
    terminal.press("\r");
    terminal.wait("Go back before this message");
    terminal.press("second");
    terminal.wait("› second words");
    terminal.press("\r");
    terminal.wait("↺ Back before: second words");
    terminal.press("\r");
    terminal.wait("Three.");
    assert_eq!(provider.asked.lock().unwrap()[2].1["model"], "eyes");
    terminal.until("the end of the work", |shown| !shown.contains("Esc to stop"));

    // The earlier one is lost while its name is on the screen: this one goes on.
    terminal.press("/resume");
    terminal.press("\r");
    terminal.wait("Earlier conversations");
    let sessions = std::fs::read_dir(place.top.join("home/sessions")).unwrap().flatten();
    for journal in sessions.map(|it| it.path().join("journal.jsonl")) {
        if std::fs::read_to_string(&journal).unwrap().contains("Two.") {
            std::fs::remove_file(journal).unwrap();
        }
    }
    terminal.press("\r");
    terminal.wait("unknown session");
    terminal.press("/cost");
    terminal.press("\r");
    terminal.wait("p/eyes");
    terminal.press("/exit");
    terminal.press("\r");
    assert_eq!(terminal.leaves(), 0);
}
