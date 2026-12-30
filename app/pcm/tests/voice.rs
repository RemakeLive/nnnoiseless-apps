use nnnoiseless_pcm::{Pipeline, VoiceFilter, MODELS};

fn signal() -> Vec<f32> {
    (0..6059).map(|i| (i as f32 * 0.027).sin() * 0.3).collect()
}

#[test]
fn packets_match_the_tray_sample_for_sample() {
    for model in MODELS {
        let input = signal();
        let mut expected = vec![0.; VoiceFilter::DELAY];
        Pipeline::new(model, VoiceFilter::SAMPLE_RATE)
            .unwrap()
            .push(&input, true, &mut expected)
            .unwrap();
        assert!(expected.iter().any(|&x| x != 0.));
        let mut filter = VoiceFilter::new(model).unwrap();
        for size in [1, 128, 480, 960, 4096] {
            filter.reset();
            let mut packets = input.clone();
            packets.resize(expected.len(), 0.);
            for packet in packets.chunks_mut(size) {
                filter.process(packet).unwrap();
            }
            assert_eq!(packets, expected, "{model}, packet size {size}");
        }
    }
}

#[test]
fn reconnect_drops_previous_speech_and_partial_frames() {
    for model in MODELS {
        let mut filter = VoiceFilter::new(model).unwrap();
        filter.process(&mut signal()).unwrap();
        filter.reset();
        let mut silence = [0.; VoiceFilter::DELAY * 3];
        filter.process(&mut []).unwrap();
        filter.process(&mut silence).unwrap();
        assert_eq!(silence, [0.; VoiceFilter::DELAY * 3], "{model}");
    }
}

#[test]
fn invalid_input_does_not_poison_next_packet() {
    assert!(VoiceFilter::new("unsupported").is_err());
    let mut filter = VoiceFilter::new("tiny").unwrap();
    let mut input = signal();
    input[1] = f32::INFINITY;
    input[8] = f32::NAN;
    filter.process(&mut input).unwrap();
    assert!(input.iter().all(|x| x.is_finite()));
}
