use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};

use zbus::blocking::Connection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::Message;

static PORTAL_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ask the desktop to bind Ctrl+Super+Space, then forward each press.
///
/// The portal may show its own dialog. A failure here leaves the panel usable
/// from a desktop shortcut that runs this program and resets `active_flag` so
/// the user can retry `spotlight --bind` in the same session.
pub fn bind_in_background(sender: glib::Sender<()>, active_flag: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        if let Err(error) = bind(sender) {
            eprintln!("spotlight: {error}");
        }
        active_flag.store(false, Ordering::Release);
    });
}

fn bind(sender: glib::Sender<()>) -> Result<(), Box<dyn std::error::Error>> {
    let connection = Connection::session()?;
    // Register host app_id so xdg-desktop-portal (GNOME 47+ / KDE) attributes GlobalShortcuts
    // cleanly to `dev.mmlo.Spotlight` even on this independent zbus connection.
    if let Ok(registry) = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.host.portal.Registry",
    ) {
        let opts: HashMap<&str, Value<'_>> = HashMap::new();
        let _ = registry.call::<_, _, ()>("Register", &("dev.mmlo.Spotlight", opts));
    }
    let unique = connection
        .unique_name()
        .ok_or("the session bus has no unique name")?
        .as_str()
        .to_string();
    let proxy = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.GlobalShortcuts",
    )?;

    let seq = PORTAL_SEQ.fetch_add(1, Ordering::Relaxed);
    let create_token = format!("spotlightc{}_{seq}", std::process::id());
    let session_token = format!("spotlights{}_{seq}", std::process::id());
    let create_path = request_path(&unique, &create_token);
    let mut create_signals = signal_stream(&connection, &create_path)?;
    let mut create_options: HashMap<&str, Value<'_>> = HashMap::new();
    create_options.insert("handle_token", Value::from(create_token.as_str()));
    create_options.insert("session_handle_token", Value::from(session_token.as_str()));
    let returned: OwnedObjectPath = proxy.call("CreateSession", &(create_options,))?;
    let response = next_message(&connection, &mut create_signals, &create_path, &returned)?;
    let (code, results) = response_body(&response)?;
    if code != 0 {
        return Err(format!("the shortcut session was not created ({code})").into());
    }
    let session = results
        .get("session_handle")
        .and_then(|value| {
            value.downcast_ref::<String>().ok().or_else(|| {
                value
                    .try_clone()
                    .ok()
                    .and_then(|v| OwnedObjectPath::try_from(v).ok())
                    .map(|p| p.to_string())
            })
        })
        .ok_or("the shortcut session did not return a handle")?;
    let session_path = ObjectPath::try_from(session.as_str())?;

    let bind_token = format!("spotlightb{}_{seq}", std::process::id());
    let bind_path = request_path(&unique, &bind_token);
    let mut bind_signals = signal_stream(&connection, &bind_path)?;
    let desc_text = spotlight::i18n::tr("portal.shortcut_desc");
    let mut description: HashMap<&str, Value<'_>> = HashMap::new();
    description.insert("description", Value::from(desc_text.as_str()));
    description.insert("preferred_trigger", Value::from("CTRL+LOGO+space"));
    let shortcuts = vec![("toggle", description)];
    let mut bind_options: HashMap<&str, Value<'_>> = HashMap::new();
    bind_options.insert("handle_token", Value::from(bind_token.as_str()));
    let returned: OwnedObjectPath = proxy.call(
        "BindShortcuts",
        &(session_path, shortcuts, "", bind_options),
    )?;
    let response = next_message(&connection, &mut bind_signals, &bind_path, &returned)?;
    let (code, _) = response_body(&response)?;
    if code != 0 {
        return Err(format!("the shortcut was not bound ({code})").into());
    }

    let activated = proxy.receive_signal("Activated")?;
    for message in activated {
        let Ok(body) = message
            .body()
            .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
        else {
            continue;
        };
        if body.0.as_str() == session.as_str() && body.1 == "toggle" {
            let _ = sender.send(());
        }
    }
    Ok(())
}

fn request_path(unique: &str, token: &str) -> String {
    let name = unique.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/request/{name}/{token}")
}

fn signal_stream<'a>(
    connection: &'a Connection,
    path: &str,
) -> Result<zbus::blocking::SignalIterator<'a>, Box<dyn std::error::Error>> {
    let request = zbus::blocking::Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        path,
        "org.freedesktop.portal.Request",
    )?;
    Ok(request.receive_signal("Response")?)
}

fn next_message(
    connection: &Connection,
    signals: &mut zbus::blocking::SignalIterator<'_>,
    predicted: &str,
    returned: &OwnedObjectPath,
) -> Result<zbus::Message, Box<dyn std::error::Error>> {
    if returned.as_str() != predicted {
        let mut fallback_signals = signal_stream(connection, returned.as_str())?;
        return fallback_signals
            .next()
            .ok_or_else(|| "the desktop portal closed the shortcut request".into());
    }
    signals
        .next()
        .ok_or_else(|| "the desktop portal closed the shortcut request".into())
}

fn response_body(
    message: &Message,
) -> Result<(u32, HashMap<String, OwnedValue>), Box<dyn std::error::Error>> {
    Ok(message.body().deserialize()?)
}
