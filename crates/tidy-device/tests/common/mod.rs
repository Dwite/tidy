//! Test wires: scripted bytes, and a wire backed by `tidy-sim`. Synthetic data only (P40).
#![allow(dead_code, clippy::unused_async_trait_impl)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use plist::{Dictionary, Value};
use tidy_core::{DeviceError, DeviceInfo, Transport, Udid};
use tidy_device::{Connector, Service, Wire};
use tidy_sim::{LookupOptions, SimDevice};

pub const FAKE_UDID: &str = "00000000-0000000000000000";

pub fn info() -> DeviceInfo {
    DeviceInfo {
        udid: Udid::parse(FAKE_UDID).unwrap(),
        transport: Transport::Usb,
    }
}

pub fn xml(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    v.to_writer_xml(&mut out).unwrap();
    out
}

pub fn binary(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    out
}

/// `len_be4 + payload`.
pub fn framed(payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

pub fn dict(pairs: Vec<(&str, Value)>) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert(k.to_owned(), v);
    }
    Value::Dictionary(d)
}

/// Eight bytes of PNG signature and nothing else. Enough for the signature check.
pub fn tiny_png() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&[0, 0, 0, 13]);
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&[0; 13]);
    png
}

/// Splits one framed request into its decoded plist.
pub fn request_of(sent: &[u8]) -> Value {
    assert!(sent.len() > 4, "request has no payload");
    let len = u32::from_be_bytes(sent[..4].try_into().unwrap()) as usize;
    assert_eq!(len, sent.len() - 4, "request length header is wrong");
    Value::from_reader(std::io::Cursor::new(&sent[4..])).unwrap()
}

// ---- scripted wire ---------------------------------------------------------------------------------------

pub enum Script {
    /// The connection serves these bytes, framing included.
    Serve(Vec<u8>),
    /// The connection opens and then never answers.
    Hang,
    /// The connection serves these bytes, then never answers again.
    ServeThenHang(Vec<u8>),
    ConnectFails(DeviceError),
}

#[derive(Clone, Default)]
pub struct Scripted {
    scripts: Arc<Mutex<VecDeque<Script>>>,
    /// Every request written, framed, in order.
    pub sent: Arc<Mutex<Vec<Vec<u8>>>>,
    pub services: Arc<Mutex<Vec<Service>>>,
}

impl Scripted {
    pub fn new(scripts: Vec<Script>) -> Self {
        Self {
            scripts: Arc::new(Mutex::new(scripts.into())),
            ..Self::default()
        }
    }

    pub fn serving(reply: &[u8]) -> Self {
        Self::new(vec![Script::Serve(framed(reply))])
    }
}

pub struct ScriptWire {
    input: VecDeque<u8>,
    hang: bool,
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Wire for ScriptWire {
    async fn send(&mut self, bytes: &[u8]) -> Result<(), DeviceError> {
        self.sent.lock().unwrap().push(bytes.to_vec());
        Ok(())
    }

    async fn recv(&mut self, len: usize) -> Result<Vec<u8>, DeviceError> {
        if self.hang && self.input.len() < len {
            std::future::pending::<()>().await;
        }
        if self.input.len() < len {
            return Err(DeviceError::Gone);
        }
        Ok(self.input.drain(..len).collect())
    }
}

impl Connector for Scripted {
    type Wire = ScriptWire;

    async fn connect(&self, service: Service) -> Result<ScriptWire, DeviceError> {
        self.services.lock().unwrap().push(service);
        let next = self.scripts.lock().unwrap().pop_front();
        match next.expect("a connection with no script") {
            Script::Serve(bytes) => Ok(ScriptWire {
                input: bytes.into(),
                hang: false,
                sent: self.sent.clone(),
            }),
            Script::Hang => Ok(ScriptWire {
                input: VecDeque::new(),
                hang: true,
                sent: self.sent.clone(),
            }),
            Script::ServeThenHang(bytes) => Ok(ScriptWire {
                input: bytes.into(),
                hang: true,
                sent: self.sent.clone(),
            }),
            Script::ConnectFails(e) => Err(e),
        }
    }

    async fn udid(&self) -> Result<Udid, DeviceError> {
        Ok(Udid::parse(FAKE_UDID).unwrap())
    }
}

// ---- wire backed by tidy-sim -----------------------------------------------------------------------------

/// A phone made of `SimDevice`. It speaks the wire: it parses each framed request with `plist` and answers
/// with a framed reply. It logs the command name of every request.
#[derive(Clone)]
pub struct SimConnector {
    sim: Arc<Mutex<SimDevice>>,
    pub log: Arc<Mutex<Vec<String>>>,
    pub png: Arc<Mutex<Option<Vec<u8>>>>,
}

impl SimConnector {
    pub fn new(sim: SimDevice) -> Self {
        Self {
            sim: Arc::new(Mutex::new(sim)),
            log: Arc::default(),
            png: Arc::new(Mutex::new(Some(tiny_png()))),
        }
    }

    pub fn sim(&self) -> std::sync::MutexGuard<'_, SimDevice> {
        self.sim.lock().unwrap()
    }

    pub fn commands(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

pub struct SimWire {
    sim: Arc<Mutex<SimDevice>>,
    log: Arc<Mutex<Vec<String>>>,
    png: Arc<Mutex<Option<Vec<u8>>>>,
    service: Service,
    out: VecDeque<u8>,
}

impl SimWire {
    fn answer(&mut self, req: &Value) -> Vec<u8> {
        let d = req.as_dictionary().expect("request is a dictionary");
        match self.service {
            Service::SpringBoard => {
                let name = d["command"].as_string().unwrap().to_owned();
                self.log.lock().unwrap().push(name.clone());
                match name.as_str() {
                    "getIconState" => {
                        assert_eq!(d["formatVersion"].as_string(), Some("2"));
                        self.sim.lock().unwrap().get_icon_state()
                    }
                    "getHomeScreenIconMetrics" => self.sim.lock().unwrap().metrics(),
                    "getIconPNGData" => {
                        let id = d["bundleId"].as_string().unwrap();
                        let known = self.sim.lock().unwrap().state().apps.contains_key(id);
                        match (&*self.png.lock().unwrap(), known) {
                            (Some(png), true) => {
                                binary(&dict(vec![("pngData", Value::Data(png.clone()))]))
                            }
                            _ => binary(&dict(vec![])),
                        }
                    }
                    "getHomeScreenWallpaperPNGData" => match &*self.png.lock().unwrap() {
                        Some(png) => binary(&dict(vec![("pngData", Value::Data(png.clone()))])),
                        None => binary(&dict(vec![("error", "Unsupported".into())])),
                    },
                    other => panic!("sim wire got a command it does not know: {other}"),
                }
            }
            Service::InstallationProxy => {
                let name = d["Command"].as_string().unwrap().to_owned();
                self.log.lock().unwrap().push(name.clone());
                assert_eq!(name, "Lookup");
                let o = d["ClientOptions"].as_dictionary().unwrap();
                let opts = LookupOptions {
                    application_type: o["ApplicationType"].as_string().unwrap().to_owned(),
                    show_placeholders: o
                        .get("ShowPlaceholders")
                        .and_then(Value::as_boolean)
                        .unwrap_or(false),
                    return_attributes: o.get("ReturnAttributes").map(|v| {
                        v.as_array()
                            .unwrap()
                            .iter()
                            .map(|s| s.as_string().unwrap().to_owned())
                            .collect()
                    }),
                };
                self.sim.lock().unwrap().lookup(&opts)
            }
        }
    }
}

impl Wire for SimWire {
    async fn send(&mut self, bytes: &[u8]) -> Result<(), DeviceError> {
        let req = request_of(bytes);
        let reply = self.answer(&req);
        self.out.extend(framed(&reply));
        Ok(())
    }

    async fn recv(&mut self, len: usize) -> Result<Vec<u8>, DeviceError> {
        if self.out.len() < len {
            return Err(DeviceError::Gone);
        }
        Ok(self.out.drain(..len).collect())
    }
}

impl Connector for SimConnector {
    type Wire = SimWire;

    async fn connect(&self, service: Service) -> Result<SimWire, DeviceError> {
        Ok(SimWire {
            sim: self.sim.clone(),
            log: self.log.clone(),
            png: self.png.clone(),
            service,
            out: VecDeque::new(),
        })
    }

    async fn udid(&self) -> Result<Udid, DeviceError> {
        Ok(Udid::parse(self.sim().udid()).unwrap())
    }
}
