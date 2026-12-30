//! The terminal: one process for each command, held with all its children in a Windows job.
//!
//! A command that takes long goes on, and is looked at again later. Its whole output is in a
//! file: the model gets what is new, cut in the middle when it is long.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
    Globalization::{CP_OEMCP, MultiByteToWideChar},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        },
    },
};

use crate::{catalog, config};

/// Characters of an output that the model sees: its beginning, and more of its end.
pub const HEAD: usize = 8_000;
pub const TAIL: usize = 20_000;
/// A command that writes more has gone wrong.
const MOST_OUTPUT: u64 = 50 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Bash,
    PowerShell,
}

/// The processes of one command. Closing it stops them all, also if the harness dies.
pub struct Job(HANDLE);

// The handle of a job can be used from any thread.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    fn new() -> Result<Self> {
        // SAFETY: no name and default rights; the handle is checked, then owned.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(std::io::Error::last_os_error()).context("cannot create a job");
        }
        let job = Self(job);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the structure is the one of this class, with its own size.
        let done = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        if done == 0 {
            return Err(std::io::Error::last_os_error()).context("cannot set up a job");
        }
        Ok(job)
    }

    fn stop(&self) {
        // SAFETY: the handle lives as long as `self`.
        unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: owned, and closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// Puts a process that was created asleep in a job of its own, then starts it.
pub fn hold(process: HANDLE, id: u32) -> Result<Job> {
    let job = Job::new()?;
    // SAFETY: the job is open, and the caller holds the process.
    if unsafe { AssignProcessToJobObject(job.0, process) } == 0 {
        return Err(std::io::Error::last_os_error()).context("cannot hold the process");
    }
    wake(id)?;
    Ok(job)
}

/// Starts a process that was created asleep. Asleep, it cannot start another outside the job.
fn wake(process: u32) -> Result<()> {
    // SAFETY: plain calls on handles checked here and closed here.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if list == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error()).context("cannot list the threads");
        }
        let mut entry =
            THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut woken = false;
        let mut more = Thread32First(list, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == process {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    woken |= ResumeThread(thread) != u32::MAX;
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(list, &mut entry) != 0;
        }
        CloseHandle(list);
        if !woken {
            bail!("cannot start the process");
        }
    }
    Ok(())
}

pub struct Running {
    pub id: u64,
    pub command: String,
    job: Job,
    log: PathBuf,
    written: Arc<AtomicU64>,
    /// How much of the output the model has seen.
    seen: Mutex<u64>,
    started: Instant,
    stopped: AtomicBool,
    too_long: Arc<AtomicBool>,
    /// The exit code, and how long it took.
    end: watch::Receiver<Option<(i32, Duration)>>,
}

/// The commands of one session.
pub struct Shells {
    bash: Result<PathBuf, String>,
    /// Where the outputs are kept.
    folder: PathBuf,
    /// Where each command begins: a `cd` is only for its own.
    root: PathBuf,
    next: AtomicU64,
    all: Mutex<Vec<Arc<Running>>>,
}

pub struct Report {
    pub text: String,
    /// None while it runs.
    pub code: Option<i32>,
}

impl Shells {
    pub fn new(bash: Option<PathBuf>, folder: PathBuf, root: PathBuf) -> Self {
        // After a resumed session, the first outputs are still there.
        let kept = std::fs::read_dir(&folder).map_or(0, |files| files.count() as u64);
        Self {
            bash: find_bash(bash).map_err(|error| error.to_string()),
            folder,
            root,
            next: AtomicU64::new(kept + 1),
            all: Mutex::default(),
        }
    }

    pub fn has_bash(&self) -> bool {
        self.bash.is_ok()
    }

    /// Runs a command, and comes back when it ends, after `wait`, or when all is cancelled.
    /// `show` gets the latest output while it runs.
    pub async fn run(
        &self,
        kind: Kind,
        command: &str,
        wait: Duration,
        cancel: &CancellationToken,
        show: impl FnMut(String),
    ) -> Result<Report> {
        let running = self.launch(kind, command, &self.root)?;
        let report = self.wait(&running, wait, cancel, show).await;
        self.tidy(running.id, &report);
        Ok(report)
    }

    /// Runs a command of the user in a folder, to its end or to `longest`.
    pub async fn run_apart(
        &self,
        command: &str,
        folder: &Path,
        longest: Duration,
        cancel: &CancellationToken,
        show: impl FnMut(String),
    ) -> Result<Report> {
        let kind = if self.has_bash() { Kind::Bash } else { Kind::PowerShell };
        let running = self.launch(kind, command, folder)?;
        let stop = async {
            tokio::time::sleep(longest).await;
            running.stop();
            std::future::pending::<Report>().await
        };
        let report = tokio::select! {
            report = self.wait(&running, longest * 2, cancel, show) => report,
            report = stop => report,
        };
        self.tidy(running.id, &report);
        Ok(report)
    }

    fn script(&self, id: u64) -> PathBuf {
        self.folder.join(format!("{id}.script"))
    }

    fn tidy(&self, id: u64, report: &Report) {
        if report.code.is_some() {
            let _ = std::fs::remove_file(self.script(id));
        }
    }

    fn launch(&self, kind: Kind, command: &str, cwd: &Path) -> Result<Arc<Running>> {
        std::fs::create_dir_all(&self.folder)?;
        let id = self.next.fetch_add(1, SeqCst);
        let running = Arc::new(self.start(kind, id, command, &self.script(id), cwd)?);
        self.all.lock().unwrap().push(running.clone());
        Ok(running)
    }

    fn start(
        &self,
        kind: Kind,
        id: u64,
        command: &str,
        script: &Path,
        cwd: &Path,
    ) -> Result<Running> {
        // The command goes through a file: no quoting to get wrong, and no limit of length.
        let mut shell = match kind {
            Kind::Bash => {
                let bash = self.bash.as_ref().map_err(|error| anyhow::anyhow!("{error}"))?;
                std::fs::write(script, command.replace("\r\n", "\n") + "\n")?;
                let mut shell = Command::new(bash);
                shell.arg(script.to_string_lossy().replace('\\', "/"));
                shell
            }
            Kind::PowerShell => {
                std::fs::write(script, command)?;
                let mut shell = Command::new("powershell.exe");
                shell.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-OutputFormat", "Text"]);
                shell.arg("-Command").arg(format!(
                    "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); \
                     $OutputEncoding = [Console]::OutputEncoding; \
                     $ProgressPreference = 'SilentlyContinue'; $global:LASTEXITCODE = 0; \
                     try {{ . ([scriptblock]::Create([IO.File]::ReadAllText({}))) }} \
                     catch {{ $_ | Out-String | Write-Host; exit 1 }}; \
                     exit $global:LASTEXITCODE",
                    powershell_word(script),
                ));
                shell
            }
        };
        let (mut reader, writer) = std::io::pipe()?;
        shell
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            // Nothing may wait for a person, nor draw for one.
            .envs([
                ("GIT_PAGER", "cat"),
                ("PAGER", "cat"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("NO_COLOR", "1"),
                ("TERM", "dumb"),
                ("PYTHONIOENCODING", "utf-8"),
            ])
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        shell.envs(git_settings());
        for name in secrets() {
            shell.env_remove(name);
        }

        let log = self.folder.join(format!("{id}.log"));
        let mut file = File::create(&log)?;
        let mut child = shell.spawn().context("cannot start the shell")?;
        // It holds the end of the pipe where the command writes.
        drop(shell);
        let job = hold(child.as_raw_handle(), child.id()).inspect_err(|_| {
            let _ = child.kill();
        })?;

        let started = Instant::now();
        let written = Arc::new(AtomicU64::new(0));
        let too_long = Arc::new(AtomicBool::new(false));
        let (ended, end) = watch::channel(None);
        let running = Running {
            id,
            command: command.into(),
            job,
            log,
            written: written.clone(),
            seen: Mutex::new(0),
            started,
            stopped: AtomicBool::new(false),
            too_long: too_long.clone(),
            end,
        };
        // Both threads use the job, which `Running` owns: they get a handle of their own.
        let job = Arc::new(duplicate(&running.job)?);
        let reading = {
            let job = job.clone();
            std::thread::spawn(move || {
                let mut bytes = [0; 16 * 1024];
                while let Ok(count @ 1..) = reader.read(&mut bytes) {
                    if file.write_all(&bytes[..count]).is_err() {
                        break;
                    }
                    let total = written.fetch_add(count as u64, SeqCst) + count as u64;
                    if total > MOST_OUTPUT {
                        too_long.store(true, SeqCst);
                        job.stop();
                        break;
                    }
                }
            })
        };
        std::thread::spawn(move || {
            let code = child.wait().ok().and_then(|status| status.code());
            // What it left behind would hold the output open, and work without anyone knowing.
            job.stop();
            let _ = reading.join();
            let _ = ended.send(Some((code.unwrap_or(-1), started.elapsed())));
        });
        Ok(running)
    }

    async fn wait(
        &self,
        running: &Running,
        wait: Duration,
        cancel: &CancellationToken,
        mut show: impl FnMut(String),
    ) -> Report {
        let deadline = tokio::time::sleep(wait);
        tokio::pin!(deadline);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut shown = *running.seen.lock().unwrap();
        loop {
            tokio::select! {
                () = running.ended() => break,
                _ = &mut deadline => break,
                _ = cancel.cancelled() => {
                    running.stop();
                    running.ended().await;
                    break;
                }
                _ = tick.tick() => {
                    let written = running.written.load(SeqCst);
                    if written > shown {
                        shown = written;
                        let from = written.saturating_sub(4_000);
                        show(clean(&running.bytes(from, written)));
                    }
                }
            }
        }
        self.report(running)
    }

    fn report(&self, running: &Running) -> Report {
        let end = *running.end.borrow();
        let mut text = running.fresh(end.is_some());
        if text.is_empty() {
            text = "(no new output)".into();
        }
        let state = match end {
            Some((code, took)) => {
                self.all.lock().unwrap().retain(|other| other.id != running.id);
                let why = if running.too_long.load(SeqCst) {
                    "stopped: it wrote more than 50 MB"
                } else if running.stopped.load(SeqCst) {
                    "stopped"
                } else {
                    "ended"
                };
                format!("{why} | exit code {code} | {:.1} s", took.as_secs_f64())
            }
            None => format!(
                "still running after {:.0} s | id {} | terminal_check waits for it or stops it",
                running.started.elapsed().as_secs_f64(),
                running.id
            ),
        };
        text.push_str(&format!("\n[{state}]"));
        Report { text, code: end.map(|(code, _)| code) }
    }

    /// Looks again at a command that was still running.
    pub async fn check(
        &self,
        id: u64,
        wait: Duration,
        stop: bool,
        cancel: &CancellationToken,
        show: impl FnMut(String),
    ) -> Result<Report> {
        let running = {
            let all = self.all.lock().unwrap();
            all.iter().find(|running| running.id == id).cloned()
        };
        let running = running.with_context(|| format!("no command {id} is running"))?;
        if stop {
            running.stop();
            running.ended().await;
        }
        let report = self.wait(&running, wait, cancel, show).await;
        self.tidy(id, &report);
        Ok(report)
    }

    /// What still runs, in words for the model.
    pub fn left(&self) -> Option<String> {
        let all = self.all.lock().unwrap();
        let lines = all.iter().map(|running| {
            let state = match *running.end.borrow() {
                Some((code, _)) => format!("ended with code {code}, output not read"),
                None => "still running".into(),
            };
            let line = running.command.lines().next().unwrap_or_default();
            format!("- id {}: {line} ({state})", running.id)
        });
        let lines: Vec<_> = lines.collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    pub fn stop_all(&self) {
        for running in self.all.lock().unwrap().drain(..) {
            running.stop();
        }
    }
}

impl Drop for Shells {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn duplicate(job: &Job) -> Result<Job> {
    use windows_sys::Win32::{
        Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle},
        System::Threading::GetCurrentProcess,
    };
    let mut copy = std::ptr::null_mut();
    // SAFETY: the source is open, and the copy is checked then owned.
    let done = unsafe {
        let me = GetCurrentProcess();
        DuplicateHandle(me, job.0, me, &mut copy, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    if done == 0 {
        return Err(std::io::Error::last_os_error()).context("cannot share the job");
    }
    Ok(Job(copy))
}

impl Running {
    async fn ended(&self) {
        let _ = self.end.clone().wait_for(Option::is_some).await;
    }

    fn stop(&self) {
        if self.end.borrow().is_none() {
            self.stopped.store(true, SeqCst);
            self.job.stop();
        }
    }

    fn bytes(&self, from: u64, to: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        if let Ok(mut file) = File::open(&self.log)
            && file.seek(SeekFrom::Start(from)).is_ok()
        {
            let _ = file.take(to - from).read_to_end(&mut bytes);
        }
        bytes
    }

    /// The output that the model has not seen.
    fn fresh(&self, ended: bool) -> String {
        let mut seen = self.seen.lock().unwrap();
        let from = *seen;
        let mut to = self.written.load(SeqCst);
        // Enough bytes for the characters kept, whatever their size.
        let (head, tail) = (HEAD as u64 * 4, TAIL as u64 * 4);
        if to - from <= head + tail {
            let mut bytes = self.bytes(from, to);
            if !ended {
                // A letter may be only half written.
                let half = half_letter(&bytes);
                bytes.truncate(bytes.len() - half);
                to -= half as u64;
            }
            *seen = to;
            return shorten(&clean(&bytes), HEAD, TAIL, &self.whole());
        }
        *seen = to;
        let first = clean(&self.bytes(from, from + head));
        let last = clean(&self.bytes(to - tail, to));
        let first = &first[..first.floor_char_boundary(HEAD)];
        let last = &last[last.ceil_char_boundary(last.len().saturating_sub(TAIL))..];
        format!(
            "{first}\n[... {} KB in the middle not shown, {} ...]\n{last}",
            (to - from) / 1024,
            self.whole()
        )
    }

    fn whole(&self) -> String {
        format!("whole output in {}", self.log.display())
    }
}

/// Keeps the beginning and the end of a text.
pub fn shorten(text: &str, head: usize, tail: usize, whole: &str) -> String {
    if text.len() <= head + tail {
        return text.into();
    }
    let first = &text[..text.floor_char_boundary(head)];
    let last = &text[text.ceil_char_boundary(text.len() - tail)..];
    let left = text.len() - first.len() - last.len();
    format!("{first}\n[... {left} characters not shown, {whole} ...]\n{last}")
}

/// Bytes at the end that begin a letter without finishing it.
fn half_letter(bytes: &[u8]) -> usize {
    let start = bytes.len().saturating_sub(3);
    for at in (start..bytes.len()).rev() {
        let length = match bytes[at] {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            0x80..=0xBF => continue,
            _ => return 0,
        };
        let there = bytes.len() - at;
        return if there < length { there } else { 0 };
    }
    0
}

/// What a person would read: no colour codes, and only the last state of a progress line.
fn clean(bytes: &[u8]) -> String {
    let mut text = String::new();
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let line = match std::str::from_utf8(line) {
            Ok(line) => line.to_string(),
            Err(_) => from_console(line),
        };
        let body = line.trim_end_matches(['\n', '\r']);
        let last = body.rsplit('\r').next().unwrap_or_default();
        let mut rest = last.chars().peekable();
        while let Some(letter) = rest.next() {
            match letter {
                '\u{1b}' => match rest.next() {
                    Some('[') => {
                        rest.by_ref().find(|c| ('@'..='~').contains(c));
                    }
                    Some(']') => {
                        while let Some(c) = rest.next() {
                            if c == '\u{7}' || c == '\u{1b}' && rest.next_if_eq(&'\\').is_some() {
                                break;
                            }
                        }
                    }
                    _ => {}
                },
                '\t' => text.push('\t'),
                letter if letter.is_control() => {}
                letter => text.push(letter),
            }
        }
        if line.ends_with('\n') {
            text.push('\n');
        }
    }
    text.truncate(text.trim_end().len());
    text
}

/// The old programs of Windows write in the page of the console, not in UTF-8.
fn from_console(bytes: &[u8]) -> String {
    let length = bytes.len() as i32;
    // SAFETY: the sizes are those of the slices.
    unsafe {
        let mut wide = vec![0u16; bytes.len()];
        let room = wide.len() as i32;
        let count =
            MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), length, wide.as_mut_ptr(), room);
        if count <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&wide[..count as usize])
    }
}

/// A folder of the project that looks like the inside of `.git` could else make `git status` run
/// any program. Added to what the user set in the same way.
pub fn git_settings() -> [(String, String); 3] {
    let count = std::env::var("GIT_CONFIG_COUNT").ok().and_then(|it| it.parse().ok());
    let count: usize = count.unwrap_or(0);
    [
        ("GIT_CONFIG_COUNT".into(), (count + 1).to_string()),
        (format!("GIT_CONFIG_KEY_{count}"), "safe.bareRepository".into()),
        (format!("GIT_CONFIG_VALUE_{count}"), "explicit".into()),
    ]
}

/// Variables with keys, of the providers or of another service: no command needs them.
pub fn secrets() -> Vec<String> {
    // A mistake in the file must not give away the keys that it named before.
    static LAST: Mutex<Option<config::Config>> = Mutex::new(None);
    let config = {
        let mut last = LAST.lock().unwrap();
        if let Ok(config) = config::Config::load() {
            *last = Some(config);
        }
        last.clone().unwrap_or_default()
    };
    let told = config.providers.into_iter().chain(config::opencode());
    let mut names: Vec<_> = told.filter_map(|provider| provider.key_env).collect();
    names.extend(config::home().map(|home| catalog::secrets(&home)).unwrap_or_default());
    let all = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok());
    names.extend(all.filter(|name| name.to_uppercase().ends_with("KEY")));
    names
}

fn powershell_word(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "''"))
}

fn find_bash(chosen: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = chosen {
        if path.is_file() {
            return Ok(path);
        }
        bail!("{} does not exist", path.display());
    }
    let usual = [
        ("ProgramFiles", "Git/bin/bash.exe"),
        ("ProgramFiles(x86)", "Git/bin/bash.exe"),
        ("LOCALAPPDATA", "Programs/Git/bin/bash.exe"),
    ];
    let usual = usual.iter().filter_map(|(variable, place)| {
        Some(PathBuf::from(std::env::var_os(variable)?).join(place))
    });
    // Never the `bash.exe` of the path: that of Windows opens WSL, another system.
    let beside_git = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .find(|folder| folder.join("git.exe").is_file())
            .and_then(|folder| Some(folder.parent()?.join("bin/bash.exe")))
    });
    usual
        .chain(beside_git)
        .find(|path| path.is_file())
        .context("Git Bash was not found: install Git, or set `bash` in config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shells(name: &str) -> (Shells, PathBuf) {
        let folder = std::env::temp_dir().join(format!("nunc-{name}-{}", uuid::Uuid::new_v4()));
        let work = folder.join("l'été $x");
        std::fs::create_dir_all(&work).unwrap();
        (Shells::new(None, work.join("log"), work), folder)
    }

    async fn run(shells: &Shells, kind: Kind, command: &str, seconds: u64) -> Report {
        let cancel = CancellationToken::new();
        let wait = Duration::from_secs(seconds);
        shells.run(kind, command, wait, &cancel, |_| {}).await.unwrap()
    }

    #[tokio::test]
    async fn bash_keeps_accents_quotes_and_codes() {
        let (shells, folder) = shells("bash");
        let said = run(&shells, Kind::Bash, "echo \"déjà 'é' \\$x\" && exit 7", 20).await;
        assert!(said.text.starts_with("déjà 'é' $x\n"), "{}", said.text);
        assert_eq!(said.code, Some(7));
        let said =
            run(&shells, Kind::Bash, "echo out; echo oops >&2; read x; echo \"[$x]\"", 20).await;
        assert!(said.text.starts_with("out\noops\n[]"), "{}", said.text);
        drop(shells);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test]
    async fn powershell_keeps_accents_and_codes() {
        let (shells, folder) = shells("ps");
        let kind = Kind::PowerShell;
        let said = run(&shells, kind, "\"déjà\"; cmd /c exit 7", 30).await;
        assert!(said.text.starts_with("déjà"), "{}", said.text);
        assert_eq!(said.code, Some(7));
        let said = run(&shells, kind, "exit 3", 30).await;
        assert_eq!(said.code, Some(3));
        let said = run(&shells, kind, "echo a && echo b", 30).await;
        assert_eq!(said.code, Some(1));
        assert!(said.text.contains("&&"), "{}", said.text);
        drop(shells);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test]
    async fn each_command_begins_at_the_project() {
        let (shells, folder) = shells("begins");
        // The second `cd` would fail in the folder of the first.
        for command in ["mkdir -p sub && cd sub && pwd -W", "cd sub && pwd -W"] {
            let said = run(&shells, Kind::Bash, command, 20).await;
            assert!(said.code == Some(0) && said.text.contains("$x/sub\n"), "{}", said.text);
        }
        let said = run(&shells, Kind::PowerShell, "cd sub; (Get-Location).Path", 30).await;
        assert!(said.text.contains("$x\\sub"), "{}", said.text);
        let said = run(&shells, Kind::Bash, "pwd -W", 20).await;
        assert!(said.text.contains("$x\n"), "{}", said.text);
        drop(shells);
        let _ = std::fs::remove_dir_all(folder);
    }

    fn alive(process: &str) -> bool {
        let list = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {process}"), "/NH", "/FO", "CSV"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&list.stdout).contains(&format!("\"{process}\""))
    }

    const CHILD: &str = "$p = Start-Process ping -ArgumentList '-n 60 127.0.0.1' -NoNewWindow \
                         -PassThru; \"pid=$($p.Id)\";";

    fn child(text: &str) -> String {
        let after = text.split("pid=").nth(1).unwrap();
        after.chars().take_while(char::is_ascii_digit).collect()
    }

    #[tokio::test]
    async fn what_a_command_leaves_behind_ends_with_it() {
        let (shells, folder) = shells("left");
        let start = Instant::now();
        let said = run(&shells, Kind::PowerShell, CHILD, 30).await;
        assert_eq!(said.code, Some(0), "{}", said.text);
        assert!(start.elapsed() < Duration::from_secs(20));
        assert!(!alive(&child(&said.text)));
        drop(shells);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test]
    async fn a_long_command_goes_on_and_stops_with_its_children() {
        let (shells, folder) = shells("long");
        let said = run(&shells, Kind::PowerShell, &format!("{CHILD} sleep 60"), 4).await;
        assert_eq!(said.code, None);
        let child = child(&said.text);
        assert!(alive(&child));
        assert!(shells.left().unwrap().contains("still running"));
        let cancel = CancellationToken::new();
        let soon = Duration::from_millis(100);
        let said = shells.check(1, soon, true, &cancel, |_| {}).await.unwrap();
        assert!(said.text.contains("[stopped |"), "{}", said.text);
        assert!(!alive(&child));
        assert!(shells.left().is_none());
        assert!(shells.check(1, soon, false, &cancel, |_| {}).await.is_err());
        drop(shells);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test]
    async fn cancelling_stops_at_once_and_each_look_tells_only_what_is_new() {
        let (shells, folder) = shells("cancel");
        let said = run(&shells, Kind::Bash, "echo one; sleep 3; echo two; sleep 60", 1).await;
        assert!(said.text.starts_with("one\n[still"), "{}", said.text);
        let cancel = CancellationToken::new();
        let wait = Duration::from_secs(4);
        let said = shells.check(1, wait, false, &cancel, |_| {}).await.unwrap();
        assert!(said.text.starts_with("two\n[still"), "{}", said.text);
        let start = Instant::now();
        let later = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            later.cancel();
        });
        let wait = Duration::from_secs(50);
        let said = shells.check(1, wait, false, &cancel, |_| {}).await.unwrap();
        assert!(said.code.is_some() && start.elapsed() < Duration::from_secs(5));
        drop(shells);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test]
    async fn a_long_output_keeps_both_ends_and_a_file() {
        let (shells, folder) = shells("output");
        let said = run(&shells, Kind::Bash, "echo first; seq 1 200000; echo last", 30).await;
        assert!(said.text.starts_with("first\n1\n2\n"));
        assert!(said.text.contains("\nlast\n[ended"));
        assert!(said.text.len() < 30_000, "{}", said.text.len());
        assert!(std::fs::metadata(shells.folder.join("1.log")).unwrap().len() > 1_000_000);
        drop(shells);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn output_is_made_readable() {
        assert_eq!(clean(b"\x1b[31mred\x1b[0m\r\n 10%\r 100%\nend"), "red\n 100%\nend");
        assert_eq!(clean(b"\x1b]0;title\x07x"), "x");
        assert_eq!(half_letter("dé".as_bytes()), 0);
        assert_eq!(half_letter(&"dé".as_bytes()[..2]), 1);
        assert_eq!(shorten("éééé", 3, 2, "all"), "é\n[... 4 characters not shown, all ...]\né");
    }
}
