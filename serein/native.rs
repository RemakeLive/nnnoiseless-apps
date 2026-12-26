//! Optional host module, compiled into a trusted Serein build only.
//! Keep this out of the sandboxed extension.
use discord_voice::{Frame, audio::VoiceEndpoint};
use nnnoiseless_pcm::VoiceFilter;

pub struct Noiseless(pub VoiceFilter);

impl VoiceEndpoint for Noiseless {
    fn reset(&mut self) {
        self.0.reset();
    }

    fn outgoing(&mut self, frame: &mut Frame) -> bool {
        self.0.process(frame).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_call_resets_without_leaking_delayed_audio() {
        for model in nnnoiseless_pcm::MODELS {
            let mut endpoint: Box<dyn VoiceEndpoint> =
                Box::new(Noiseless(VoiceFilter::new(model).unwrap()));
            let mut frame = [0.25; 960];
            assert!(endpoint.outgoing(&mut frame));
            assert_eq!(frame, [0.; 960]);
            frame.fill(0.2);
            assert!(endpoint.outgoing(&mut frame));
            assert!(frame.iter().all(|sample| sample.is_finite()));
            endpoint.reset();
            frame.fill(0.1);
            assert!(endpoint.outgoing(&mut frame));
            assert_eq!(frame, [0.; 960]);
        }
    }
}
