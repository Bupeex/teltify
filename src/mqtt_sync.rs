use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct MqttSyncClient {
    tx: mpsc::UnboundedSender<MqttCmd>,
    inbox: Arc<Mutex<Vec<(String, String)>>>,
    connected: Arc<AtomicBool>,
    last_err: Arc<Mutex<Option<String>>>,
}

enum MqttCmd {
    Subscribe(String),
    Publish(String, String, bool),
    Reconnect,
}

pub fn mqtt_safe_tag(tag: &str) -> String {
    tag.trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            '#' | '+' | '/' | '\\' | ' ' | '\t' | '\r' | '\n' => '_',
            _ => c,
        })
        .collect()
}

fn encode_varint(mut len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(4);
    loop {
        let mut b = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            b |= 0x80;
        }
        out.push(b);
        if len == 0 {
            break;
        }
    }
    out
}

fn encode_str(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(2 + b.len());
    out.push(((b.len() >> 8) & 0xff) as u8);
    out.push((b.len() & 0xff) as u8);
    out.extend_from_slice(b);
    out
}

fn build_connect(client_id: &str) -> Vec<u8> {
    let var_header = [0x00, 0x04, b'M', b'Q', b'T', b'T', 0x04, 0x02, 0x00, 0x3c];
    let payload = encode_str(client_id);
    let rem = encode_varint(var_header.len() + payload.len());
    let mut pkt = Vec::with_capacity(1 + rem.len() + var_header.len() + payload.len());
    pkt.push(0x10);
    pkt.extend_from_slice(&rem);
    pkt.extend_from_slice(&var_header);
    pkt.extend_from_slice(&payload);
    pkt
}

fn build_subscribe(msg_id: u16, topic: &str) -> Vec<u8> {
    let t = encode_str(topic);
    let rem = encode_varint(2 + t.len() + 1);
    let mut pkt = Vec::with_capacity(1 + rem.len() + 2 + t.len() + 1);
    pkt.push(0x82);
    pkt.extend_from_slice(&rem);
    pkt.push(((msg_id >> 8) & 0xff) as u8);
    pkt.push((msg_id & 0xff) as u8);
    pkt.extend_from_slice(&t);
    pkt.push(0x00);
    pkt
}

fn build_publish(topic: &str, payload: &str, retain: bool) -> Vec<u8> {
    let t = encode_str(topic);
    let p = payload.as_bytes();
    let rem = encode_varint(t.len() + p.len());
    let mut pkt = Vec::with_capacity(1 + rem.len() + t.len() + p.len());
    pkt.push(if retain { 0x31 } else { 0x30 });
    pkt.extend_from_slice(&rem);
    pkt.extend_from_slice(&t);
    pkt.extend_from_slice(p);
    pkt
}

impl MqttSyncClient {
    pub fn new() -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<MqttCmd>();
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let inbox_bg = inbox.clone();
        let connected = Arc::new(AtomicBool::new(false));
        let connected_bg = connected.clone();
        let last_err = Arc::new(Mutex::new(None::<String>));
        let last_err_bg = last_err.clone();

        tokio::spawn(async move {
            // Siempre usar el mismo broker primario para que todos los PCs coincidan en la misma red
            let primary_broker = "broker.emqx.io:1883";
            let backup_broker = "broker.hivemq.com:1883";
            let mut primary_fails: u32 = 0;
            let mut subs: HashSet<String> = HashSet::new();
            let mut pending_pubs: Vec<(String, String, bool)> = Vec::new();
            let mut msg_id: u16 = 1;
            let client_id = format!("teltify_rust_{}", rand::random::<u32>());

            loop {
                connected_bg.store(false, Ordering::SeqCst);
                let addr = if primary_fails >= 3 {
                    backup_broker
                } else {
                    primary_broker
                };

                let conn_res = tokio::time::timeout(Duration::from_secs(6), TcpStream::connect(addr)).await;
                let mut stream = match conn_res {
                    Ok(Ok(s)) => {
                        primary_fails = 0;
                        s
                    }
                    Ok(Err(e)) => {
                        primary_fails = primary_fails.saturating_add(1);
                        if let Ok(mut g) = last_err_bg.lock() {
                            *g = Some(format!("connect {}: {}", addr, e));
                        }
                        while let Ok(cmd) = rx.try_recv() {
                            match cmd {
                                MqttCmd::Subscribe(t) => {
                                    subs.insert(t);
                                }
                                MqttCmd::Publish(t, p, r) => {
                                    if pending_pubs.len() < 32 {
                                        pending_pubs.push((t, p, r));
                                    }
                                }
                                MqttCmd::Reconnect => {}
                            }
                        }
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        continue;
                    }
                    Err(_) => {
                        primary_fails = primary_fails.saturating_add(1);
                        if let Ok(mut g) = last_err_bg.lock() {
                            *g = Some(format!("timeout {}", addr));
                        }
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        continue;
                    }
                };

                if stream.write_all(&build_connect(&client_id)).await.is_err() {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }

                let mut buf = Vec::with_capacity(8192);
                let mut tmp = [0u8; 4096];
                let mut got_connack = false;
                if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(4), stream.read(&mut tmp)).await {
                    if n > 0 {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.len() >= 4 && (buf[0] >> 4) == 2 {
                            got_connack = buf[3] == 0;
                            let rem = buf[1] as usize;
                            if buf.len() >= 2 + rem {
                                buf.drain(..2 + rem);
                            }
                        }
                    }
                }
                if !got_connack {
                    if let Ok(mut g) = last_err_bg.lock() {
                        *g = Some(format!("no connack {}", addr));
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }

                connected_bg.store(true, Ordering::SeqCst);
                if let Ok(mut g) = last_err_bg.lock() {
                    *g = None;
                }
                crate::native_audio::log_audio(&format!(
                    "[PRESENCE_NET_DEBUG] mqtt_connected broker={} subs_count={}",
                    addr,
                    subs.len()
                ));

                for t in &subs {
                    msg_id = msg_id.wrapping_add(1).max(1);
                    let _ = stream.write_all(&build_subscribe(msg_id, t)).await;
                }
                for (t, p, r) in pending_pubs.drain(..) {
                    let _ = stream.write_all(&build_publish(&t, &p, r)).await;
                }
                let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
                ping_interval.tick().await;

                loop {
                    tokio::select! {
                        cmd_opt = rx.recv() => {
                            match cmd_opt {
                                Some(MqttCmd::Subscribe(t)) => {
                                    if subs.insert(t.clone()) {
                                        msg_id = msg_id.wrapping_add(1).max(1);
                                        if stream.write_all(&build_subscribe(msg_id, &t)).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                                Some(MqttCmd::Publish(t, p, r)) => {
                                    if stream.write_all(&build_publish(&t, &p, r)).await.is_err() {
                                        break;
                                    }
                                }
                                Some(MqttCmd::Reconnect) => {
                                    break;
                                }
                                None => return,
                            }
                        }
                        _ = ping_interval.tick() => {
                            if stream.write_all(&[0xC0, 0x00]).await.is_err() {
                                break;
                            }
                        }
                        read_res = stream.read(&mut tmp) => {
                            match read_res {
                                Ok(0) => {
                                    if let Ok(mut g) = last_err_bg.lock() {
                                        *g = Some(format!("broker_closed {}", addr));
                                    }
                                    crate::native_audio::log_audio(&format!(
                                        "[PRESENCE_NET_DEBUG] mqtt_disconnected broker={} reason=eof_by_broker",
                                        addr
                                    ));
                                    break;
                                }
                                Err(e) => {
                                    if let Ok(mut g) = last_err_bg.lock() {
                                        *g = Some(format!("read {}: {}", addr, e));
                                    }
                                    crate::native_audio::log_audio(&format!(
                                        "[PRESENCE_NET_DEBUG] mqtt_disconnected broker={} reason='{}'",
                                        addr, e
                                    ));
                                    break;
                                }
                                Ok(n) => {
                                    buf.extend_from_slice(&tmp[..n]);
                                    loop {
                                        if buf.len() < 2 {
                                            break;
                                        }
                                        let byte0 = buf[0];
                                        let mut mult = 1usize;
                                        let mut rem_len = 0usize;
                                        let mut idx = 1usize;
                                        let mut complete = false;
                                        while idx < buf.len() && idx < 5 {
                                            let eb = buf[idx];
                                            idx += 1;
                                            rem_len += ((eb & 0x7f) as usize) * mult;
                                            mult *= 128;
                                            if (eb & 0x80) == 0 {
                                                complete = true;
                                                break;
                                            }
                                        }
                                        if !complete || buf.len() < idx + rem_len {
                                            break;
                                        }
                                        let body = buf[idx..idx + rem_len].to_vec();
                                        buf.drain(..idx + rem_len);
                                        let ptype = byte0 >> 4;
                                        if ptype == 3 && body.len() >= 2 {
                                            let tlen = ((body[0] as usize) << 8) | (body[1] as usize);
                                            let mut pos = 2 + tlen;
                                            if pos <= body.len() {
                                                let topic = String::from_utf8_lossy(&body[2..pos]).to_string();
                                                let qos = (byte0 >> 1) & 0x03;
                                                if qos > 0 {
                                                    pos += 2;
                                                }
                                                if pos <= body.len() {
                                                    let payload = String::from_utf8_lossy(&body[pos..]).to_string();
                                                    if let Ok(mut g) = inbox_bg.lock() {
                                                        if g.len() < 120 {
                                                            g.push((topic, payload));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                connected_bg.store(false, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });

        Self {
            tx,
            inbox,
            connected,
            last_err,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_err.lock().ok().and_then(|g| g.clone())
    }

    pub fn subscribe(&self, topic: impl Into<String>) {
        let _ = self.tx.send(MqttCmd::Subscribe(topic.into()));
    }

    pub fn publish(&self, topic: impl Into<String>, payload: impl Into<String>) {
        let _ = self.tx.send(MqttCmd::Publish(topic.into(), payload.into(), false));
    }

    pub fn publish_retained(&self, topic: impl Into<String>, payload: impl Into<String>) {
        let _ = self.tx.send(MqttCmd::Publish(topic.into(), payload.into(), true));
    }

    pub fn drain(&self) -> Vec<(String, String)> {
        if let Ok(mut g) = self.inbox.lock() {
            std::mem::take(&mut *g)
        } else {
            Vec::new()
        }
    }

    pub fn reconnect(&self) {
        let _ = self.tx.send(MqttCmd::Reconnect);
    }
}

#[cfg(test)]
mod tests {
    use super::mqtt_safe_tag;
    use std::time::Duration;

    #[test]
    fn mqtt_safe_tag_strips_wildcards() {
        let a = mqtt_safe_tag("Nazaret#621");
        let b = mqtt_safe_tag("zDropp#Arg");
        assert_eq!(a, "nazaret_621");
        assert_eq!(b, "zdropp_arg");
        assert!(!a.contains('#') && !a.contains('+') && !a.contains('/'));
        assert!(!b.contains('#') && !b.contains('+') && !b.contains('/'));
    }

    #[test]
    fn mqtt_live_presence_and_jam_roundtrip() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let c1 = super::MqttSyncClient::new();
            let c2 = super::MqttSyncClient::new();
            let t_pres = format!("teltify/presence/{}", mqtt_safe_tag("Nazaret#621"));
            let t_jam = format!("teltify/jam/TELFI-TEST-{}", rand::random::<u16>());
            c2.subscribe(t_pres.clone());
            c1.subscribe(t_jam.clone());
            c2.subscribe(t_jam.clone());

            for _ in 0..30 {
                if c1.is_connected() && c2.is_connected() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            assert!(c1.is_connected() && c2.is_connected(), "both MQTT clients must stay connected");

            c1.publish_retained(t_pres.clone(), r#"{"tag":"Nazaret#621","status":"online"}"#);
            c2.publish(t_jam.clone(), r#"{"kind":"join","tag":"zDropp#Arg"}"#);

            let mut got_pres = false;
            let mut got_join = false;
            for _ in 0..25 {
                for (t, p) in c2.drain() {
                    if t == t_pres && p.contains("Nazaret#621") {
                        got_pres = true;
                    }
                }
                for (t, p) in c1.drain() {
                    if t == t_jam && p.contains("zDropp#Arg") {
                        got_join = true;
                    }
                }
                if got_pres && got_join {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            assert!(got_pres, "c2 must receive retained presence without #");
            assert!(got_join, "c1 must receive Jam join");
            assert!(c1.is_connected() && c2.is_connected(), "connections must remain alive");
        });
    }

    #[test]
    fn friend_req_inbox_retained_roundtrip() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sender = super::MqttSyncClient::new();
            let receiver = super::MqttSyncClient::new();
            let nonce = rand::random::<u16>();
            let to_safe = format!("{}_{}", mqtt_safe_tag("zDropp#Arg"), nonce);
            let from_safe = format!("{}_{}", mqtt_safe_tag("Nazaret#621"), nonce);
            let inbox_topic = format!("teltify/friend_req_inbox/{}/{}", to_safe, from_safe);

            for _ in 0..30 {
                if sender.is_connected() && receiver.is_connected() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            assert!(sender.is_connected() && receiver.is_connected());

            let exact_topic = format!("teltify/friend_req/{}", to_safe);
            receiver.subscribe(exact_topic.clone());
            tokio::time::sleep(Duration::from_millis(400)).await;

            sender.publish(
                exact_topic.clone(),
                r#"{"kind":"send","status":"pending","from_tag":"Nazaret#621"}"#,
            );
            let mut got_req = false;
            for _ in 0..25 {
                for (t, p) in receiver.drain() {
                    if t == exact_topic && p.contains("Nazaret#621") && p.contains("pending") {
                        got_req = true;
                    }
                }
                if got_req {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            assert!(got_req, "recipient must receive friend request on exact topic");
        });
    }
}
