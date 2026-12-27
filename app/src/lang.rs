use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(true);

pub fn set_english(english: bool) {
    ENGLISH.store(english, Ordering::Relaxed);
}

pub fn tr(key: &'static str) -> &'static str {
    let (es, en) = match key {
        "title" => ("Micrófono limpio", "Denoised Microphone"),
        "general" => ("General", "General"),
        "devices" => ("Dispositivos", "Devices"),
        "settings" => ("Ajustes", "Settings"),
        "mic" => ("Micrófono", "Microphone"),
        "sink" => ("Salida", "Output"),
        "default" => ("Predeterminado del sistema", "System default"),
        "unavailable" => ("No disponible", "Unavailable"),
        "off" => ("Apagado", "Off"),
        "suppression" => ("Supresión de ruido", "Noise suppression"),
        "gain" => ("Ganancia de salida", "Output gain"),
        "reset_gain" => ("Restablecer", "Reset gain"),
        "gain_hint" => (
            "Ajusta en vivo todos los micrófonos virtuales y monitores.",
            "Adjust all virtual microphones and monitors live.",
        ),
        "peak" => ("Pico de salida", "Output peak"),
        "refresh" => ("Actualizar lista", "Refresh devices"),
        "overload" => ("Sobrecarga de audio", "Audio overload"),
        "limiting" => ("Limitando picos", "Limiting peaks"),
        "feedback_loop" => (
            "El audio vuelve a un dispositivo virtual de denoise-tray. Elige otro dispositivo.",
            "Audio loops back into a denoise-tray virtual device. Choose another device.",
        ),
        "model" => ("Modelo IA", "AI model"),
        "start" => ("Iniciar", "Start"),
        "stop" => ("Detener", "Stop"),
        "enabled" => ("Activo", "Enabled"),
        "name" => ("Nombre", "Name"),
        "kind" => ("Tipo", "Type"),
        "monitor" => ("Escuchar en", "Monitor on"),
        "aec" => ("Cancelar eco del PC", "Cancel PC echo"),
        "aec_ref" => ("Referencia", "Reference"),
        "monitor_source" => ("Monitor:", "Monitor:"),
        #[cfg(windows)]
        "cable_missing" => (
            "Activa ambos extremos de audio de este cable en Windows",
            "Enable both audio endpoints of this cable in Windows",
        ),
        #[cfg(windows)]
        "cable_loop" => (
            "Elige un dispositivo físico para evitar realimentación.",
            "Select a physical device to avoid feedback.",
        ),
        #[cfg(windows)]
        "no_cable" => (
            "Instala VB-Cable, pulsa Actualizar lista y elige el micro virtual en la llamada.",
            "Install VB-Cable, press Refresh devices, then pick the virtual mic in the call.",
        ),
        #[cfg(windows)]
        "setup_cable" => ("Instalar cable de audio", "Install audio cable"),
        #[cfg(windows)]
        "setup_later" => ("Más tarde", "Later"),
        #[cfg(windows)]
        "apply" => (
            "Elige en la llamada el micrófono virtual que aparece en Dispositivos.",
            "In the call app, select the virtual microphone shown on Devices.",
        ),
        #[cfg(not(windows))]
        "apply" => (
            "Los cambios se aplican al iniciar el audio.",
            "Changes apply when you start audio.",
        ),
        "language" => ("Idioma", "Language"),
        "languages" => ("Español|English", "Español|English"),
        "theme" => ("Tema", "Theme"),
        "themes" => (
            "Claro|Oscuro|Sistema|Océano|Bosque|Solarized",
            "Light|Dark|System|Ocean|Forest|Solarized",
        ),
        "show_all_devices" => ("Mostrar todos los dispositivos", "Show all devices"),
        "show" => ("Mostrar", "Show"),
        "power" => ("Iniciar/Detener", "Start/Stop"),
        "quit" => ("Salir", "Quit"),
        "empty" => (
            "Activa al menos un dispositivo en Dispositivos.",
            "Enable at least one device on the Devices tab.",
        ),
        "no_input" => (
            "No hay micrófono disponible.",
            "No microphone is available.",
        ),
        "mic_fallback" => (
            "No se pudo abrir el micrófono. Las salidas seguirán funcionando.",
            "Could not open the microphone. Outputs will keep running.",
        ),
        "no_output" => ("No hay salida disponible.", "No output is available."),
        "audio" => ("Error de audio", "Audio error"),
        "aec_error" => (
            "No se pudo capturar la referencia de reproducción. El micrófono sigue sin cancelación de eco.",
            "Could not capture the playback reference. The microphone continues without echo cancellation.",
        ),
        "disconnect" => (
            "¿Se desconectó el dispositivo?",
            "Was the device disconnected?",
        ),
        "format" => ("Formato de audio no compatible", "Unsupported audio format"),
        "connect" => (
            "No se pudo conectar a PipeWire",
            "Could not connect to PipeWire",
        ),
        "stream" => ("Error de flujo de PipeWire", "PipeWire stream failed"),
        "route_timeout" => (
            "Tiempo de espera agotado al enlazar el dispositivo de PipeWire",
            "Timed out waiting for a PipeWire device link",
        ),
        "registration_timeout" => (
            "Tiempo de espera agotado al registrar el nodo de PipeWire",
            "Timed out registering the PipeWire node",
        ),
        "disconnected" => ("PipeWire desconectado", "PipeWire disconnected"),
        "serialize" => (
            "No se pudo serializar el formato SPA",
            "SPA format serialization failed",
        ),
        "invalid" => ("Formato SPA no válido", "Invalid SPA format"),
        "tray" => ("Bandeja no disponible", "Tray unavailable"),
        "panic" => ("Falló el hilo de audio", "Audio thread panicked"),
        _ => return key,
    };
    if ENGLISH.load(Ordering::Relaxed) {
        en
    } else {
        es
    }
}
