//! Gravacao de tela do proprio GNOME (org.gnome.Mutter.ScreenCast): grava um
//! monitor pelo nome do conector, sem janela de permissao, e entrega os quadros
//! num no do PipeWire.

use std::collections::HashMap;
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, Value};

const DEST: &str = "org.gnome.Mutter.ScreenCast";

pub struct ScreenCast {
    conn: Connection,
    session: OwnedObjectPath,
    pub node_id: u32,
}

impl ScreenCast {
    /// Comeca a gravar `connector` (ex. `HDMI-A-1`). Espera o GNOME subir por
    /// ate `wait`, para funcionar logo depois do login.
    pub fn start(connector: &str, cursor: bool, wait: Duration) -> Result<Self, String> {
        let conn = Connection::session().map_err(|e| format!("D-Bus: {e}"))?;
        let deadline = Instant::now() + wait;
        let session: OwnedObjectPath = loop {
            let res = Proxy::new(&conn, DEST, "/org/gnome/Mutter/ScreenCast", DEST)
                .and_then(|p| p.call("CreateSession", &(HashMap::<&str, Value>::new(),)));
            match res {
                Ok(path) => break path,
                Err(e) if Instant::now() >= deadline => {
                    return Err(format!(
                        "couldn't use GNOME screen recording (Mutter ScreenCast): {e}"
                    ))
                }
                Err(_) => std::thread::sleep(Duration::from_secs(2)),
            }
        };
        let node_id = {
            let sp = Proxy::new(
                &conn,
                DEST,
                session.as_ref(),
                "org.gnome.Mutter.ScreenCast.Session",
            )
            .map_err(|e| e.to_string())?;

            let mut props: HashMap<&str, Value> = HashMap::new();
            // 0 = sem cursor, 1 = cursor desenhado na imagem.
            props.insert("cursor-mode", Value::U32(u32::from(cursor)));
            let stream: OwnedObjectPath = sp
                .call("RecordMonitor", &(connector, props))
                .map_err(|e| format!("couldn't record monitor {connector}: {e}"))?;
            let stp = Proxy::new(
                &conn,
                DEST,
                stream.as_ref(),
                "org.gnome.Mutter.ScreenCast.Stream",
            )
            .map_err(|e| e.to_string())?;
            let mut added = stp
                .receive_signal("PipeWireStreamAdded")
                .map_err(|e| e.to_string())?;
            sp.call_method("Start", &())
                .map_err(|e| format!("ScreenCast Start: {e}"))?;
            let msg = added
                .next()
                .ok_or("GNOME didn't deliver the PipeWire stream")?;
            let (node_id,): (u32,) = msg.body().deserialize().map_err(|e| e.to_string())?;
            node_id
        };
        Ok(Self {
            conn,
            session,
            node_id,
        })
    }

    pub fn session_handle(&self) -> (Connection, OwnedObjectPath) {
        (self.conn.clone(), self.session.clone())
    }
}

impl Drop for ScreenCast {
    fn drop(&mut self) {
        if let Ok(sp) = Proxy::new(
            &self.conn,
            DEST,
            self.session.as_ref(),
            "org.gnome.Mutter.ScreenCast.Session",
        ) {
            let _ = sp.call_method("Stop", &());
        }
    }
}

/// Bloqueia ate o GNOME encerrar a gravacao (ex. monitor desconectado).
/// Roda em outra thread, com a conexao de `session_handle`.
pub fn wait_closed(conn: Connection, session: OwnedObjectPath) {
    if let Ok(sp) = Proxy::new(
        &conn,
        DEST,
        session.as_ref(),
        "org.gnome.Mutter.ScreenCast.Session",
    ) {
        if let Ok(mut closed) = sp.receive_signal("Closed") {
            let _ = closed.next();
        }
    }
}
