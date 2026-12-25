//! Connects the pure session to iced: threads, file dialogs and messages.

use crate::view;
use gui_core::{
    run, CableHost, Cables, Effect, Error, Event, Job, JobEvent, JobId, LiveControl, Ports, Session,
};
use iced::{
    futures::channel::{mpsc as stream, oneshot},
    keyboard::{self, key::Named, Key},
    Element, Subscription, Task,
};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};

#[derive(Clone, Debug)]
pub enum Message {
    Session(Event),
    PickInput,
    PickOutput,
    PickModel,
    RefreshDevices,
    /// Opens or closes the dialog for virtual cables.
    ShowCables(bool),
    /// Virtual cables were created or removed, so the devices changed too.
    CablesSwitched(Result<Cables, Error>),
    /// A dialog closed without a choice.
    Dismissed,
}

pub struct Shell {
    session: Session,
    ports: Ports,
    /// Stops the current job when set.
    cancel: Arc<AtomicBool>,
    /// Reaches the current job, if it is live.
    control: Option<mpsc::Sender<LiveControl>>,
    cables_open: bool,
}

impl Drop for Shell {
    fn drop(&mut self) {
        // Closing the window must also release the microphone.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Shell {
    pub fn boot(ports: Ports, input: Option<PathBuf>) -> (Self, Task<Message>) {
        let mut shell = Self {
            session: Session::new(ports.denoiser.models()),
            ports,
            cancel: Arc::default(),
            control: None,
            cables_open: false,
        };
        let devices = Task::batch([shell.list_devices(), shell.list_cables()]);
        let load = input.map_or(Task::none(), |path| {
            shell.update(Message::Session(Event::Load(path)))
        });
        (shell, Task::batch([devices, load]))
    }

    pub fn view(&self) -> Element<'_, Message> {
        view::root(&self.session, self.cables_open)
    }

    pub fn subscription(&self) -> Subscription<Message> {
        if !self.cables_open {
            return Subscription::none();
        }
        keyboard::listen().filter_map(|event| match event {
            keyboard::Event::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => Some(Message::ShowCables(false)),
            _ => None,
        })
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Session(event) => match self.session.handle(event) {
                Some(effect) => self.perform(effect),
                None => Task::none(),
            },
            Message::PickInput => Task::perform(
                rfd::AsyncFileDialog::new()
                    .add_filter("WAV", &["wav", "WAV"])
                    .pick_file(),
                |file| picked(file, Event::Load),
            ),
            Message::PickModel => Task::perform(
                rfd::AsyncFileDialog::new()
                    .add_filter("RNNoise model", &["rnn"])
                    .pick_file(),
                |file| picked(file, Event::AddModel),
            ),
            Message::PickOutput => {
                let stem = PathBuf::from(self.session.name());
                let stem = stem.file_stem().unwrap_or_default().to_string_lossy();
                Task::perform(
                    rfd::AsyncFileDialog::new()
                        .add_filter("WAV", &["wav"])
                        .set_file_name(format!("{stem}-denoised.wav"))
                        .save_file(),
                    |file| picked(file, Event::Save),
                )
            }
            Message::RefreshDevices => Task::batch([self.list_devices(), self.list_cables()]),
            Message::ShowCables(open) => {
                self.cables_open = open;
                if open {
                    self.list_cables()
                } else {
                    Task::none()
                }
            }
            Message::CablesSwitched(cables) => Task::batch([
                self.update(Message::Session(Event::CablesSwitched(cables))),
                self.list_devices(),
            ]),
            Message::Dismissed => Task::none(),
        }
    }

    fn list_devices(&self) -> Task<Message> {
        let host = Arc::clone(&self.ports.host);
        ask(
            move || host.devices(),
            |devices| Message::Session(Event::Devices(devices)),
        )
    }

    fn list_cables(&mut self) -> Task<Message> {
        let generation = self.session.begin_cable_query();
        self.ask_cables(
            |host| host.cables(),
            move |cables| Message::Session(Event::Cables(generation, cables)),
        )
    }

    fn ask_cables(
        &self,
        question: impl FnOnce(&dyn CableHost) -> Result<Cables, Error> + Send + 'static,
        answer: impl FnOnce(Result<Cables, Error>) -> Message + Send + 'static,
    ) -> Task<Message> {
        let host = Arc::clone(&self.ports.cables);
        ask(move || question(&*host), answer)
    }

    fn perform(&mut self, effect: Effect) -> Task<Message> {
        if let Some(id) = effect.job() {
            return self.spawn(id, effect);
        }
        match effect {
            Effect::Control(control) => {
                // A job that just ended no longer listens, which is fine.
                if let Some(sender) = &self.control {
                    let _ = sender.send(control);
                }
            }
            Effect::SwitchCable(cable, on) => {
                return self
                    .ask_cables(move |host| host.switch(cable, on), Message::CablesSwitched);
            }
            _ => self.cancel.store(true, Ordering::Relaxed),
        }
        Task::none()
    }

    /// Runs a job on its own thread and streams its events back.
    fn spawn(&mut self, id: JobId, effect: Effect) -> Task<Message> {
        // A fresh flag, so a cancelled job that is still winding down stays cancelled.
        self.cancel = Arc::default();
        let cancel = Arc::clone(&self.cancel);
        let (control, controls) = mpsc::channel();
        self.control = Some(control);
        let ports = self.ports.clone();
        let (sender, receiver) = stream::unbounded();
        std::thread::spawn(move || {
            // The receiver is gone only when the application is closing.
            let send = |event| drop(sender.unbounded_send((id, event)));
            let job = || {
                run(
                    effect,
                    &ports,
                    Job {
                        emit: &mut |event| send(event),
                        cancelled: &|| cancel.load(Ordering::Relaxed),
                        control: &controls,
                    },
                )
            };
            // Without this a panic would leave the interface busy forever.
            if catch_unwind(AssertUnwindSafe(job)).is_err() {
                let error = Error::Invalid("The job stopped unexpectedly".into());
                send(JobEvent::Failed(error));
            }
        });
        Task::run(receiver, |(id, event)| {
            Message::Session(Event::Job(id, event))
        })
    }
}

/// Asking the sound system can block, so it happens on a thread.
fn ask<T: Send + 'static>(
    question: impl FnOnce() -> Result<T, Error> + Send + 'static,
    answer: impl FnOnce(Result<T, Error>) -> Message + Send + 'static,
) -> Task<Message> {
    let (sender, receiver) = oneshot::channel();
    std::thread::spawn(move || sender.send(question()));
    Task::perform(receiver, move |reply| {
        let failed = |_| Err(Error::Io("The sound system did not answer".into()));
        answer(reply.unwrap_or_else(failed))
    })
}

fn picked(file: Option<rfd::FileHandle>, event: fn(PathBuf) -> Event) -> Message {
    file.map_or(Message::Dismissed, |f| {
        Message::Session(event(f.path().to_owned()))
    })
}

#[cfg(test)]
mod tests;
