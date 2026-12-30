use serein_extension_sdk::{
    AppAction, AppInvocation, AppOutput, AudioSettingsPatch, Element, HostEffect, Output,
};

fn handle(input: AppInvocation) -> AppOutput {
    if input.app_event.is_some() || input.message_event.is_some() {
        return AppOutput::default();
    }
    let mode = match input.invocation.action.as_str() {
        "show" => None,
        "rnnoise" => Some("rnnoise"),
        "off" => Some("off"),
        _ => return AppOutput::default(),
    };
    let description = match mode {
        Some("rnnoise") => {
            "Pulsa Aplicar para activar RNNoise con el perfil personalizado de Serein."
        }
        Some(_) => {
            "Pulsa Aplicar para desactivar la supresión de ruido en el perfil personalizado."
        }
        None => {
            "Reduce el ruido de tu voz con RNNoise de Serein. El cambio se guarda al pulsar Aplicar."
        }
    };
    AppOutput {
        output: Output {
            panel: vec![
                Element::Heading {
                    text: "Noiseless".into(),
                },
                Element::Text {
                    text: description.into(),
                },
                Element::Button {
                    id: "rnnoise".into(),
                    label: "Usar RNNoise".into(),
                },
                Element::Button {
                    id: "off".into(),
                    label: "Desactivar supresión".into(),
                },
            ],
            ..Default::default()
        },
        effects: mode
            .into_iter()
            .map(|mode| HostEffect::AppAction {
                action: AppAction::SetAudioSettings {
                    settings: AudioSettingsPatch {
                        suppression: Some(mode.into()),
                        ..Default::default()
                    },
                },
            })
            .collect(),
    }
}

serein_extension_sdk::export!(handle);

#[cfg(test)]
mod tests {
    use super::*;
    use serein_extension_sdk::serde_json::{self, json};

    #[test]
    fn only_explicit_actions_propose_suppression() {
        for action in ["show", "other", "rnnoise", "off"] {
            let input = serde_json::from_value(json!({"action":action})).unwrap();
            let result = handle(input);
            if matches!(action, "rnnoise" | "off") {
                assert_eq!(
                    serde_json::to_value(result.effects).unwrap(),
                    json!([{
                        "type":"app_action","action":{"type":"set_audio_settings",
                        "settings":{"suppression":action,"open_microphone":false}}
                    }])
                );
            } else {
                assert!(result.effects.is_empty());
            }
        }
    }
}
