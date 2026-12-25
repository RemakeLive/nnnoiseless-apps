//! Virtual cables on Linux, through the PulseAudio protocol. PipeWire speaks it too, so
//! this one adapter serves both sound servers and needs no command-line tools.
//!
//! The server owns the cables. They outlive the application, so other programs keep
//! their device, until they are removed or the user logs out.

use gui_core::{Cable, CableHost, Cables, Device, Error};
use pulseaudio::protocol::{
    self, AuthParams, AuthReply, Command, CommandReply, LoadModuleParams, LookupReply, ModuleInfo,
    ModuleInfoList, Prop, Props, ProtocolError, PulseError, ServerInfo, SetClientNameReply,
};
use std::{
    ffi::{CStr, CString},
    io::{BufReader, Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

/// Every device of ours starts with this.
const PREFIX: &str = "nnnoiseless_";
const TIMEOUT: Duration = Duration::from_secs(5);

/// Keeps a null sink from rendering seconds ahead, which PulseAudio otherwise does.
/// PipeWire ignores it, and old PulseAudio versions refuse it.
const NO_REWINDS: &str = " norewinds=1";

/// The modules behind a cable, in the order they are loaded.
///
/// A null sink alone would do for the microphone, but many programs hide the monitor
/// of a sink. The remapped source looks like a real microphone to them.
fn modules(cable: Cable) -> &'static [(&'static CStr, &'static str)] {
    match cable {
        Cable::Microphone => &[
            (
                c"module-null-sink",
                "sink_name=nnnoiseless_feed norewinds=1 rate=48000 channels=1 channel_map=mono \
                 sink_properties=\"device.description='NNNoiseless Microphone Feed'\"",
            ),
            (
                c"module-remap-source",
                "source_name=nnnoiseless_microphone master=nnnoiseless_feed.monitor \
                 channels=1 channel_map=mono \
                 source_properties=\"device.description='NNNoiseless Microphone'\"",
            ),
        ],
        Cable::Speaker => &[(
            c"module-null-sink",
            "sink_name=nnnoiseless_speaker norewinds=1 rate=48000 channels=2 \
             sink_properties=\"device.description='NNNoiseless Speaker'\"",
        )],
    }
}

/// The endpoint this application plays into or captures from.
fn endpoint(cable: Cable) -> Device {
    let (id, name) = match cable {
        Cable::Microphone => ("nnnoiseless_feed", "NNNoiseless Microphone"),
        Cable::Speaker => ("nnnoiseless_speaker.monitor", "NNNoiseless Speaker"),
    };
    Device {
        id: Some(format!("pulseaudio:{id}")),
        name: name.into(),
    }
}

/// Whether a sound device id belongs to one of the cables.
pub(crate) fn is_cable(id: &str) -> bool {
    id.strip_prefix("pulseaudio:")
        .is_some_and(|name| name.starts_with(PREFIX))
}

/// Match only the two argument forms we send. A device name alone cannot
/// identify a route, especially when a remapped source has a different master.
fn loaded(all: &[ModuleInfo], (name, arguments): (&CStr, &str)) -> Vec<u32> {
    let plain = arguments.replace(NO_REWINDS, "");
    all.iter()
        .filter(|m| m.name.as_c_str() == name)
        .filter(|m| {
            m.argument.as_ref().is_some_and(|a| {
                a.as_bytes() == arguments.as_bytes() || a.as_bytes() == plain.as_bytes()
            })
        })
        .map(|m| m.index)
        .collect()
}

fn failure(error: ProtocolError) -> Error {
    Error::Io(match error {
        ProtocolError::ServerError(PulseError::AccessDenied) => {
            "The sound server does not let this program manage devices".into()
        }
        ProtocolError::ServerError(PulseError::NoEntity) => {
            "The sound server has no modules for virtual cables".into()
        }
        other => format!("Sound server: {other}"),
    })
}

struct Connection<S = UnixStream> {
    socket: BufReader<S>,
    version: u16,
    sequence: u32,
    usable: bool,
}

impl Connection {
    fn open() -> Result<Self, Error> {
        crate::ensure_cookie();
        let missing = || Error::Io("No PipeWire or PulseAudio server is running".into());
        let path = pulseaudio::socket_path_from_env().ok_or_else(missing)?;
        let socket = UnixStream::connect(path).map_err(|_| missing())?;
        // A stuck server must not leave the interface waiting forever.
        let timeouts = socket
            .set_read_timeout(Some(TIMEOUT))
            .and_then(|()| socket.set_write_timeout(Some(TIMEOUT)));
        timeouts.map_err(|e| Error::Io(format!("Sound server: {e}")))?;
        let mut connection = Self {
            socket: BufReader::new(socket),
            version: protocol::MAX_VERSION,
            sequence: 0,
            usable: true,
        };
        let cookie = pulseaudio::cookie_path_from_env().and_then(|p| std::fs::read(p).ok());
        // The protocol field is fixed at 256 bytes: servers reject any other
        // length even when they do not authenticate by cookie, so a missing
        // cookie file must still send a full-size blob.
        let mut cookie = cookie.unwrap_or_default();
        cookie.resize(256, 0);
        let auth: AuthReply = connection.ask(Command::Auth(AuthParams {
            version: protocol::MAX_VERSION,
            supports_shm: false,
            supports_memfd: false,
            cookie,
        }))?;
        connection.version = protocol::MAX_VERSION.min(auth.version);
        let mut props = Props::new();
        props.set(Prop::ApplicationName, c"nnnoiseless");
        let _: SetClientNameReply = connection.ask(Command::SetClientName(props))?;
        Ok(connection)
    }
}

impl<S: Read + Write> Connection<S> {
    fn send(&mut self, command: Command) -> Result<(), Error> {
        if !self.usable {
            return Err(Error::Io(
                "Sound server connection is no longer usable".into(),
            ));
        }
        self.sequence = self.sequence.wrapping_add(1);
        let socket = self.socket.get_mut();
        let result = protocol::write_command_message(socket, self.sequence, &command, self.version);
        if result.is_err() {
            self.usable = false;
        }
        result.map_err(failure)
    }

    fn ask<T: CommandReply>(&mut self, command: Command) -> Result<T, Error> {
        self.send(command)?;
        match protocol::read_reply_message(&mut self.socket, self.version) {
            Ok((sequence, reply)) if sequence == self.sequence => Ok(reply),
            Ok(_) => {
                self.usable = false;
                Err(Error::Io("Sound server reply did not match request".into()))
            }
            Err(error) => {
                // An explicit server rejection consumes a reply; transport and
                // decode errors leave the stream position uncertain.
                if !matches!(error, ProtocolError::ServerError(_)) {
                    self.usable = false;
                }
                Err(failure(error))
            }
        }
    }

    fn load(&mut self, (name, arguments): (&CStr, &str)) -> Result<u32, Error> {
        let plain = arguments.replace(NO_REWINDS, "");
        match self.load_exactly(name, arguments) {
            Err(_) if self.usable && plain != arguments => self.load_exactly(name, &plain),
            result => result,
        }
    }

    fn load_exactly(&mut self, name: &CStr, arguments: &str) -> Result<u32, Error> {
        // The reply is a bare index, which is also the shape of a lookup reply.
        let LookupReply(index) = self.ask(Command::LoadModule(LoadModuleParams {
            name: name.to_owned(),
            arguments: Some(CString::new(arguments).expect("no zero bytes")),
        }))?;
        Ok(index)
    }

    fn unload(&mut self, index: u32) -> Result<(), Error> {
        self.send(Command::UnloadModule(index))?;
        match protocol::read_ack_message(&mut self.socket) {
            Ok(sequence) if sequence == self.sequence => Ok(()),
            Ok(_) => {
                self.usable = false;
                Err(Error::Io(
                    "Sound server acknowledgement did not match request".into(),
                ))
            }
            Err(error) => {
                if !matches!(error, ProtocolError::ServerError(_)) {
                    self.usable = false;
                }
                Err(failure(error))
            }
        }
    }

    fn modules(&mut self) -> Result<ModuleInfoList, Error> {
        self.ask(Command::GetModuleInfoList)
    }

    fn cables(&mut self) -> Result<Cables, Error> {
        let info: ServerInfo = self.ask(Command::GetServerInfo)?;
        let text = |s: Option<CString>| s.unwrap_or_default().to_string_lossy().into_owned();
        let name = text(info.server_name);
        let all = self.modules()?;
        let get = |cable| is_complete(&all, cable).then(|| endpoint(cable));
        Ok(Cables {
            server: if name.contains("PipeWire") {
                name
            } else {
                format!("PulseAudio {}", text(info.server_version))
            },
            microphone: get(Cable::Microphone),
            speaker: get(Cable::Speaker),
        })
    }

    fn remove(&mut self, cable: Cable, all: &[ModuleInfo]) -> Result<(), Error> {
        for &module in modules(cable).iter().rev() {
            for index in loaded(all, module) {
                self.unload(index)?;
            }
        }
        Ok(())
    }

    fn create(&mut self, cable: Cable) -> Result<(), Error> {
        let all = self.modules()?;
        if is_complete(&all, cable) {
            return Ok(());
        }
        // Clears what an interrupted attempt may have left.
        self.remove(cable, &all)?;
        let mut created = Vec::new();
        for &module in modules(cable) {
            match self.load(module) {
                Ok(index) => created.push(index),
                Err(error) => {
                    // A rescan could pick up another client's new modules.
                    for index in created.into_iter().rev() {
                        if !self.usable {
                            break;
                        }
                        let _ = self.unload(index);
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }
}

fn is_complete(all: &[ModuleInfo], cable: Cable) -> bool {
    modules(cable).iter().all(|&m| !loaded(all, m).is_empty())
}

/// Virtual cables in the running PipeWire or PulseAudio server.
pub struct PulseCables;

impl CableHost for PulseCables {
    fn cables(&self) -> Result<Cables, Error> {
        Connection::open()?.cables()
    }

    fn switch(&self, cable: Cable, on: bool) -> Result<Cables, Error> {
        let mut connection = Connection::open()?;
        if on {
            connection.create(cable)?;
        } else {
            let all = connection.modules()?;
            connection.remove(cable, &all)?;
        }
        connection.cables()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(index: u32, name: &CStr, arguments: &str) -> ModuleInfo {
        ModuleInfo {
            index,
            name: name.to_owned(),
            argument: Some(CString::new(arguments).unwrap()),
            ..Default::default()
        }
    }

    #[test]
    fn only_our_own_modules_are_matched() {
        let [sink, source] = modules(Cable::Microphone) else {
            panic!("two modules")
        };
        let foreign = info(1, c"module-null-sink", "sink_name=nnnoiseless_feed2");
        let mut all = vec![foreign, info(2, sink.0, sink.1)];
        assert_eq!(loaded(&all, *sink), [2]);
        // Half a cable does not count as one.
        assert!(!is_complete(&all, Cable::Microphone));
        all.push(info(3, source.0, source.1));
        assert!(is_complete(&all, Cable::Microphone));
        assert!(!is_complete(&all, Cable::Speaker));
    }

    #[test]
    fn a_colliding_device_name_does_not_establish_ownership() {
        let sink = modules(Cable::Microphone)[0];
        let source = modules(Cable::Microphone)[1];
        let all = [
            info(1, sink.0, "sink_name=nnnoiseless_feed"),
            info(2, sink.0, &sink.1.replace(NO_REWINDS, "")),
            info(
                3,
                source.0,
                &source.1.replace("nnnoiseless_feed.monitor", "usb"),
            ),
            info(4, source.0, &format!("{} master=usb", source.1)),
        ];
        assert_eq!(loaded(&all, sink), [2]);
        assert!(loaded(&all, source).is_empty());
        assert!(!is_complete(&all, Cable::Microphone));
    }

    #[test]
    fn a_failed_create_unloads_only_the_returned_index_without_rescanning() {
        // Preload replies. The client appends its requests behind them.
        let mut server = std::collections::VecDeque::new();
        let version = protocol::MAX_VERSION;
        protocol::write_reply_message(&mut server, 1, &ModuleInfoList::new(), version).unwrap();
        protocol::write_reply_message(&mut server, 2, &LookupReply(73), version).unwrap();
        protocol::write_command_message(
            &mut server,
            3,
            &Command::Error(PulseError::AccessDenied),
            version,
        )
        .unwrap();
        protocol::write_ack_message(&mut server, 4).unwrap();
        let mut connection = Connection {
            socket: BufReader::new(server),
            version,
            sequence: 0,
            usable: true,
        };
        assert!(connection.create(Cable::Microphone).is_err());
        assert_eq!(connection.sequence, 4);
        let mut requests = connection.socket;
        let mut next = || {
            protocol::read_command_message(&mut requests, version)
                .unwrap()
                .1
        };
        assert!(matches!(next(), Command::GetModuleInfoList));
        assert!(matches!(next(), Command::LoadModule(_)));
        assert!(matches!(next(), Command::LoadModule(_)));
        assert!(matches!(next(), Command::UnloadModule(73)));
    }

    #[test]
    fn endpoints_are_recognized_as_cables() {
        for cable in [Cable::Microphone, Cable::Speaker] {
            assert!(is_cable(&endpoint(cable).id.unwrap()));
        }
        assert!(!is_cable("pulseaudio:alsa_input.usb"));
    }
}
