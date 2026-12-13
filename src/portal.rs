use std::collections::HashMap;

use zbus::blocking::Connection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::Message;

/// Ask the desktop to bind Ctrl+Super+Space, then forward each press.
///
/// The portal may show its own dialog. A failure here leaves the panel usable
/// from a desktop shortcut that runs this program.
pub fn bind_in_background(sender: glib::Sender<()>) {
    std::thread::spawn(move || {
        if let Err(error) = bind(sender) {
            eprintln!("spotlight: {error}");
        }
    });
}

fn bind(sender: glib::Sender<()>) -> Result<(), Box<dyn std::error::Error>> {
    let connection = Connection::session()?;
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

    let create_token = format!("spotlightc{}", std::process::id());
    let session_token = format!("spotlights{}", std::process::id());
    let create_path = request_path(&unique, &create_token);
    let mut create_signals = signal_stream(&connection, &create_path)?;
    let mut create_options: HashMap<&str, Value<'_>> = HashMap::new();
    create_options.insert("handle_token", Value::from(create_token.as_str()));
    create_options.insert("session_handle_token", Value::from(session_token.as_str()));
    let returned: OwnedObjectPath = proxy.call("CreateSession", &(create_options,))?;
    let response = next_message(&mut create_signals, &returned)?;
    let (code, results) = response_body(&response)?;
    if code != 0 {
        return Err(format!("the shortcut session was not created ({code})").into());
    }
    let session = results
        .get("session_handle")
        .and_then(|value| value.downcast_ref::<String>().ok())
        .ok_or("the shortcut session did not return a handle")?;
    let session_path = ObjectPath::try_from(session.as_str())?;

    let bind_token = format!("spotlightb{}", std::process::id());
    let bind_path = request_path(&unique, &bind_token);
    let mut bind_signals = signal_stream(&connection, &bind_path)?;
    let mut description: HashMap<&str, Value<'_>> = HashMap::new();
    description.insert("description", Value::from("Show or hide Spotlight"));
    description.insert("preferred_trigger", Value::from("CTRL+LOGO+space"));
    let shortcuts = vec![("toggle", description)];
    let mut bind_options: HashMap<&str, Value<'_>> = HashMap::new();
    bind_options.insert("handle_token", Value::from(bind_token.as_str()));
    let returned: OwnedObjectPath = proxy.call(
        "BindShortcuts",
        &(session_path, shortcuts, "", bind_options),
    )?;
    let response = next_message(&mut bind_signals, &returned)?;
    let (code, _) = response_body(&response)?;
    if code != 0 {
        return Err(format!("the shortcut was not bound ({code})").into());
    }

    let mut activated = proxy.receive_signal("Activated")?;
    while let Some(message) = activated.next() {
        let body: (OwnedObjectPath, String, u64, HashMap<String, OwnedValue>) =
            message.body().deserialize()?;
        if body.1 == "toggle" {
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
    signals: &mut zbus::blocking::SignalIterator<'_>,
    _fallback: &OwnedObjectPath,
) -> Result<zbus::Message, Box<dyn std::error::Error>> {
    signals
        .next()
        .ok_or_else(|| "the desktop portal closed the shortcut request".into())
}

fn response_body(
    message: &Message,
) -> Result<(u32, HashMap<String, OwnedValue>), Box<dyn std::error::Error>> {
    Ok(message.body().deserialize()?)
}
