use zbus::blocking::proxy::SignalIterator;
use zbus::blocking::{Connection, Proxy};

use crate::autostart::ResolvedAutostart;
use crate::timeline::Timeline;

pub const LOCK_POLICY_ENV: &str = "SATUK_SUSPEND_LOCK";
pub const MANAGER_DESTINATION: &str = "org.freedesktop.login1";
pub const MANAGER_PATH: &str = "/org/freedesktop/login1";
pub const MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";
pub const PREPARE_SIGNAL: &str = "PrepareForSleep";

pub fn lock_policy(value: Option<&str>) -> bool {
    match value {
        None => true,
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "" => true,
            "false" | "no" | "0" | "off" => false,
            _ => true,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepError {
    Connect,
    Subscribe,
}

pub trait PrepareSource {
    fn subscribe(&mut self, address: Option<&str>) -> Result<(), SleepError>;
    fn next(&mut self) -> Option<bool>;
}

#[derive(Default)]
pub struct LogindSignals {
    iterator: Option<SignalIterator<'static>>,
}

impl PrepareSource for LogindSignals {
    fn subscribe(&mut self, address: Option<&str>) -> Result<(), SleepError> {
        let connection = match address {
            Some(address) => zbus::blocking::connection::Builder::address(address)
                .map_err(|_| SleepError::Connect)?
                .build()
                .map_err(|_| SleepError::Connect)?,
            None => Connection::system().map_err(|_| SleepError::Connect)?,
        };
        let proxy = Proxy::new_owned(
            connection,
            MANAGER_DESTINATION,
            MANAGER_PATH,
            MANAGER_INTERFACE,
        )
        .map_err(|_| SleepError::Subscribe)?;
        let iterator = proxy
            .receive_signal(PREPARE_SIGNAL)
            .map_err(|_| SleepError::Subscribe)?;
        self.iterator = Some(iterator);
        Ok(())
    }

    fn next(&mut self) -> Option<bool> {
        let iterator = self.iterator.as_mut()?;
        loop {
            let message = iterator.next()?;
            match message.body().deserialize::<(bool,)>() {
                Ok((starting,)) => return Some(starting),
                Err(_) => continue,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepEvent {
    Online,
    Prepare(bool),
    Offline,
}

pub fn feed(
    source: &mut dyn PrepareSource,
    address: Option<&str>,
    mut sink: impl FnMut(SleepEvent) -> bool,
) {
    if source.subscribe(address).is_err() {
        sink(SleepEvent::Offline);
        return;
    }
    if !sink(SleepEvent::Online) {
        return;
    }
    loop {
        match source.next() {
            Some(starting) => {
                if !sink(SleepEvent::Prepare(starting)) {
                    return;
                }
            }
            None => return,
        }
    }
}

pub trait SuspendHost {
    fn timeline(&self) -> &Timeline;
    fn stop_label(&mut self, label: &str) -> bool;
    fn relaunch(&mut self, entry: &ResolvedAutostart);
    fn lock(&mut self);
}

#[derive(Debug, Default)]
pub struct Coordinator {
    sensitive: Vec<ResolvedAutostart>,
    stopped: Vec<ResolvedAutostart>,
    lock_on_sleep: bool,
}

impl Coordinator {
    pub fn new(lock_on_sleep: bool) -> Coordinator {
        Coordinator {
            sensitive: Vec::new(),
            stopped: Vec::new(),
            lock_on_sleep,
        }
    }

    pub fn watch(&mut self, entry: ResolvedAutostart) {
        self.sensitive.push(entry);
    }

    pub fn sensitive(&self) -> &[ResolvedAutostart] {
        &self.sensitive
    }

    pub fn stopped(&self) -> &[ResolvedAutostart] {
        &self.stopped
    }

    pub fn entering_sleep(&mut self, host: &mut dyn SuspendHost) {
        let policy = if self.lock_on_sleep { "lock" } else { "skip" };
        host.timeline().emit(
            "suspend",
            "suspend-requested",
            Some(serde_json::json!({ "policy": policy })),
        );
        for entry in &self.sensitive {
            let label = entry.label.clone();
            if host.stop_label(&label) {
                host.timeline().emit(
                    "suspend",
                    "suspend-stopped",
                    Some(serde_json::json!({ "label": label })),
                );
                self.stopped.push(entry.clone());
            }
        }
        if self.lock_on_sleep {
            host.lock();
        }
    }

    pub fn woke_up(&mut self, host: &mut dyn SuspendHost) {
        host.timeline().emit("suspend", "resumed", None);
        for entry in std::mem::take(&mut self.stopped) {
            let label = entry.label.clone();
            host.relaunch(&entry);
            host.timeline().emit(
                "suspend",
                "suspend-restarted",
                Some(serde_json::json!({ "label": label })),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
    use std::time::Duration;

    struct FakeSource {
        answers: Vec<Result<(), SleepError>>,
        starting: Vec<bool>,
    }

    impl PrepareSource for FakeSource {
        fn subscribe(&mut self, _address: Option<&str>) -> Result<(), SleepError> {
            match self.answers.pop() {
                Some(result) => result,
                None => Ok(()),
            }
        }

        fn next(&mut self) -> Option<bool> {
            if self.starting.is_empty() {
                None
            } else {
                Some(self.starting.remove(0))
            }
        }
    }

    fn collect(receiver: Receiver<SleepEvent>, count: usize) -> Vec<SleepEvent> {
        let mut events = Vec::new();
        for _ in 0..count {
            match receiver.recv_timeout(Duration::from_secs(2)) {
                Ok(event) => events.push(event),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        events
    }

    #[test]
    fn feed_maps_signals_and_reports_an_offline_bus_once() {
        let (sender, receiver) = channel();
        let mut source = FakeSource {
            answers: vec![Ok(())],
            starting: vec![true, false],
        };
        feed(&mut source, Some("unix:path=/nowhere"), |event| {
            sender.send(event).is_ok()
        });
        drop(sender);
        assert_eq!(
            collect(receiver, 4),
            [
                SleepEvent::Online,
                SleepEvent::Prepare(true),
                SleepEvent::Prepare(false)
            ]
        );

        let (sender, receiver) = channel();
        let mut source = FakeSource {
            answers: vec![Err(SleepError::Connect)],
            starting: Vec::new(),
        };
        feed(&mut source, None, |event| sender.send(event).is_ok());
        drop(sender);
        assert_eq!(collect(receiver, 2), [SleepEvent::Offline]);
    }

    #[test]
    fn lock_policy_defaults_to_locking() {
        assert!(lock_policy(None));
        assert!(lock_policy(Some("")));
        assert!(lock_policy(Some(" true ")));
        assert!(lock_policy(Some("YES")));
        assert!(lock_policy(Some("1")));
        assert!(lock_policy(Some("bogus")));
        assert!(!lock_policy(Some("false")));
        assert!(!lock_policy(Some("no")));
        assert!(!lock_policy(Some("0")));
        assert!(!lock_policy(Some("off")));
    }

    struct Entry {
        label: &'static str,
    }

    fn entry(label: &'static str) -> ResolvedAutostart {
        ResolvedAutostart {
            label: label.to_string(),
            display_name: None,
            command: crate::launch::ParsedCommand {
                program: "keep-alive".to_string(),
                arguments: Vec::new(),
            },
            delay: None,
            suspend_sensitive: true,
        }
    }

    struct RecordingHost {
        actions: Vec<String>,
        alive: Vec<String>,
        timeline: Timeline,
    }

    impl RecordingHost {
        fn new(alive: &[&str]) -> RecordingHost {
            RecordingHost {
                actions: Vec::new(),
                alive: alive.iter().map(|label| label.to_string()).collect(),
                timeline: Timeline::stderr(9),
            }
        }
    }

    impl SuspendHost for RecordingHost {
        fn timeline(&self) -> &Timeline {
            &self.timeline
        }

        fn stop_label(&mut self, label: &str) -> bool {
            self.actions.push(format!("stop:{label}"));
            self.alive.iter().any(|kept| kept == label)
        }

        fn relaunch(&mut self, resolved: &ResolvedAutostart) {
            self.actions.push(format!("relaunch:{}", resolved.label));
        }

        fn lock(&mut self) {
            self.actions.push("lock".to_string());
        }
    }

    fn coordinator(lock: bool, labels: &[Entry]) -> Coordinator {
        let mut coordinator = Coordinator::new(lock);
        for Entry { label } in labels {
            coordinator.watch(entry(label));
        }
        coordinator
    }

    #[test]
    fn entering_sleep_stops_only_live_sensitive_entries_then_locks() {
        let mut state = coordinator(
            true,
            &[
                Entry { label: "a" },
                Entry { label: "b" },
                Entry { label: "c" },
            ],
        );
        let mut host = RecordingHost::new(&["a", "c"]);
        state.entering_sleep(&mut host);
        assert_eq!(host.actions, ["stop:a", "stop:b", "stop:c", "lock"]);
        let stopped: Vec<String> = state
            .stopped()
            .iter()
            .map(|resolved| resolved.label.clone())
            .collect();
        assert_eq!(stopped, ["a", "c"]);
    }

    #[test]
    fn entering_sleep_with_a_skip_policy_never_locks() {
        let mut state = coordinator(false, &[Entry { label: "only" }]);
        let mut host = RecordingHost::new(&["only"]);
        state.entering_sleep(&mut host);
        assert_eq!(host.actions, ["stop:only"]);
    }

    #[test]
    fn woke_up_restarts_the_stopped_entries_in_their_original_order() {
        let mut state = coordinator(
            true,
            &[
                Entry { label: "first" },
                Entry { label: "second" },
                Entry { label: "third" },
            ],
        );
        let mut host = RecordingHost::new(&["first", "second", "third"]);
        state.entering_sleep(&mut host);
        host.actions.clear();
        host.alive = Vec::new();
        state.woke_up(&mut host);
        assert_eq!(
            host.actions,
            ["relaunch:first", "relaunch:second", "relaunch:third",]
        );
        assert!(state.stopped().is_empty());
    }

    #[test]
    fn woke_up_without_a_suspend_restarts_nothing() {
        let mut state = coordinator(true, &[Entry { label: "quiet" }]);
        let mut host = RecordingHost::new(&["quiet"]);
        state.woke_up(&mut host);
        assert!(host.actions.is_empty());
        assert!(state.stopped().is_empty());
    }

    #[test]
    fn logind_subscribe_fails_cleanly_on_a_dead_address() {
        let (sender, receiver) = channel::<Result<(), SleepError>>();
        thread_scope_address(sender);
        match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(Err(SleepError::Connect)) => {}
            Ok(Ok(())) => panic!("a dead bus address must not subscribe"),
            Ok(Err(SleepError::Subscribe)) => panic!("expected a connect failure"),
            Err(_) => panic!("the subscribe probe exceeded five seconds"),
        }
    }

    fn thread_scope_address(sender: Sender<Result<(), SleepError>>) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let address = format!(
            "unix:path={}/satuk-suspend-missing-{}/bus",
            std::env::temp_dir().display(),
            unique
        );
        std::thread::spawn(move || {
            let mut source = LogindSignals::default();
            let _ = sender.send(source.subscribe(Some(address.as_str())));
        });
    }
}
