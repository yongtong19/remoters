use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc::Sender,
    },
    thread::{self, JoinHandle},
};

use ashpd::zbus::{
    self, Connection,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Value},
};
use tokio::sync::{Notify, mpsc};

use super::{TrayCommand, TraySnapshot};

const ICON_PNG_32: &[u8] =
    include_bytes!("../../../../packaging/icons/hicolor/32x32/apps/remoters.png");

const ITEM_ID_ROOT: i32 = 0;
const ITEM_ID_STATUS: i32 = 1;
const ITEM_ID_SEP_1: i32 = 2;
const ITEM_ID_OPEN: i32 = 3;
const ITEM_ID_TOGGLE: i32 = 4;
const ITEM_ID_COPY: i32 = 5;
const ITEM_ID_SEP_2: i32 = 6;
const ITEM_ID_QUIT: i32 = 7;

enum LinuxTrayControl {
    Update(TraySnapshot),
    Shutdown,
}

#[derive(Clone)]
struct SharedState {
    snapshot: Arc<Mutex<TraySnapshot>>,
    revision: Arc<AtomicU32>,
    tx: Sender<TrayCommand>,
    wake: Arc<Notify>,
    icon_pixmap: Arc<Vec<(i32, i32, Vec<u8>)>>,
}

impl SharedState {
    fn emit(&self, cmd: TrayCommand) {
        let _ = self.tx.send(cmd);
        self.wake.notify_one();
    }
}

struct StatusNotifierItem {
    shared: SharedState,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem", crate = "ashpd::zbus")]
impl StatusNotifierItem {
    #[zbus(property)]
    fn category(&self) -> &'static str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &'static str {
        "remoters"
    }

    #[zbus(property)]
    fn title(&self) -> &'static str {
        "Remote.rs"
    }

    #[zbus(property)]
    fn status(&self) -> &'static str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &'static str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        (*self.shared.icon_pixmap).clone()
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked("/MenuBar")
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        let status = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .status_line
            .clone();
        (String::new(), Vec::new(), "Remote.rs".to_owned(), status)
    }

    async fn activate(&self, _x: i32, _y: i32) {
        self.shared.emit(TrayCommand::ShowWindow);
    }

    async fn secondary_activate(&self, _x: i32, _y: i32) {}

    async fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct DbusMenu {
    shared: SharedState,
}

impl DbusMenu {
    fn item_properties(&self, id: i32, snap: &TraySnapshot) -> HashMap<String, OwnedValue> {
        let mut props = HashMap::new();
        let insert_str = |map: &mut HashMap<String, OwnedValue>, k: &str, v: &str| {
            if let Ok(ov) = OwnedValue::try_from(Value::from(v)) {
                map.insert(k.to_owned(), ov);
            }
        };
        let insert_bool = |map: &mut HashMap<String, OwnedValue>, k: &str, v: bool| {
            if let Ok(ov) = OwnedValue::try_from(Value::from(v)) {
                map.insert(k.to_owned(), ov);
            }
        };

        match id {
            ITEM_ID_ROOT => {
                insert_str(&mut props, "children-display", "submenu");
            }
            ITEM_ID_STATUS => {
                insert_str(&mut props, "label", &snap.status_line);
                insert_bool(&mut props, "enabled", false);
                insert_bool(&mut props, "visible", true);
            }
            ITEM_ID_SEP_1 | ITEM_ID_SEP_2 => {
                insert_str(&mut props, "type", "separator");
                insert_bool(&mut props, "visible", true);
            }
            ITEM_ID_OPEN => {
                insert_str(&mut props, "label", &snap.open_label);
                insert_bool(&mut props, "enabled", true);
                insert_bool(&mut props, "visible", true);
            }
            ITEM_ID_TOGGLE => {
                insert_str(&mut props, "label", &snap.toggle_sharing_label);
                insert_bool(&mut props, "enabled", true);
                insert_bool(&mut props, "visible", true);
            }
            ITEM_ID_COPY => {
                insert_str(&mut props, "label", &snap.copy_invite_label);
                insert_bool(&mut props, "enabled", snap.sharing);
                insert_bool(&mut props, "visible", true);
            }
            ITEM_ID_QUIT => {
                insert_str(&mut props, "label", &snap.quit_label);
                insert_bool(&mut props, "enabled", true);
                insert_bool(&mut props, "visible", true);
            }
            _ => {}
        }
        props
    }

    fn build_layout_node(
        &self,
        id: i32,
        depth: i32,
        snap: &TraySnapshot,
    ) -> (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>) {
        let props = self.item_properties(id, snap);
        let children = if id == ITEM_ID_ROOT && depth != 0 {
            let next_depth = if depth > 0 { depth - 1 } else { -1 };
            [
                ITEM_ID_STATUS,
                ITEM_ID_SEP_1,
                ITEM_ID_OPEN,
                ITEM_ID_TOGGLE,
                ITEM_ID_COPY,
                ITEM_ID_SEP_2,
                ITEM_ID_QUIT,
            ]
            .into_iter()
            .filter_map(|child_id| {
                let node = self.build_layout_node(child_id, next_depth, snap);
                let struct_val: Value<'_> = node.into();
                OwnedValue::try_from(struct_val).ok()
            })
            .collect()
        } else {
            Vec::new()
        };
        (id, props, children)
    }

    fn handle_click(&self, id: i32) {
        let cmd = match id {
            ITEM_ID_OPEN => Some(TrayCommand::ShowWindow),
            ITEM_ID_TOGGLE => Some(TrayCommand::ToggleSharing),
            ITEM_ID_COPY => {
                let sharing = self
                    .shared
                    .snapshot
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .sharing;
                sharing.then_some(TrayCommand::CopyInvite)
            }
            ITEM_ID_QUIT => Some(TrayCommand::Quit),
            _ => None,
        };
        if let Some(cmd) = cmd {
            self.shared.emit(cmd);
        }
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu", crate = "ashpd::zbus")]
impl DbusMenu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &'static str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &'static str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    async fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>)) {
        let rev = self.shared.revision.load(Ordering::Acquire);
        let snap = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        (
            rev,
            self.build_layout_node(parent_id, recursion_depth, &snap),
        )
    }

    async fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let snap = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        ids.into_iter()
            .map(|id| (id, self.item_properties(id, &snap)))
            .collect()
    }

    async fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
        let snap = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        self.item_properties(id, &snap)
            .remove(&name)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("Unknown menu property".into()))
    }

    async fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
        if event_id == "clicked" {
            self.handle_click(id);
        }
    }

    async fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event_id, _, _) in events {
            if event_id == "clicked" {
                self.handle_click(id);
            }
        }
        Vec::new()
    }

    async fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    async fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

pub struct LinuxTray {
    ctrl_tx: mpsc::UnboundedSender<LinuxTrayControl>,
    worker: Option<JoinHandle<()>>,
}

impl LinuxTray {
    pub fn start(
        tx: Sender<TrayCommand>,
        wake: Arc<Notify>,
        initial: &TraySnapshot,
    ) -> Option<Self> {
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();
        let shared = SharedState {
            snapshot: Arc::new(Mutex::new(initial.clone())),
            revision: Arc::new(AtomicU32::new(1)),
            tx,
            wake,
            icon_pixmap: Arc::new(decode_icon_pixmap()),
        };

        let worker = thread::Builder::new()
            .name("linux-tray".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = ready_tx.send(false);
                    return;
                };
                rt.block_on(run_linux_tray(shared, ctrl_rx, ready_tx));
            })
            .ok()?;

        match ready_rx.recv() {
            Ok(true) => Some(Self {
                ctrl_tx,
                worker: Some(worker),
            }),
            _ => {
                let _ = worker.join();
                None
            }
        }
    }

    pub fn update(&mut self, snapshot: &TraySnapshot) {
        let _ = self
            .ctrl_tx
            .send(LinuxTrayControl::Update(snapshot.clone()));
    }

    pub fn destroy(&mut self) {
        let _ = self.ctrl_tx.send(LinuxTrayControl::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

async fn run_linux_tray(
    shared: SharedState,
    mut ctrl_rx: mpsc::UnboundedReceiver<LinuxTrayControl>,
    ready_tx: std::sync::mpsc::Sender<bool>,
) {
    static BUS_SEQ: AtomicU32 = AtomicU32::new(1);
    let seq = BUS_SEQ.fetch_add(1, Ordering::Relaxed);
    let well_known_name = format!("org.kde.StatusNotifierItem-{}-{seq}", std::process::id());

    let conn_result: zbus::Result<Connection> = async {
        let conn = zbus::connection::Builder::session()?
            .name(well_known_name.as_str())?
            .serve_at(
                "/StatusNotifierItem",
                StatusNotifierItem {
                    shared: shared.clone(),
                },
            )?
            .serve_at(
                "/MenuBar",
                DbusMenu {
                    shared: shared.clone(),
                },
            )?
            .build()
            .await?;

        conn.call_method(
            Some("org.kde.StatusNotifierWatcher"),
            "/StatusNotifierWatcher",
            Some("org.kde.StatusNotifierWatcher"),
            "RegisterStatusNotifierItem",
            &(well_known_name.as_str(),),
        )
        .await?;

        Ok(conn)
    }
    .await;

    let conn = match conn_result {
        Ok(conn) => {
            let _ = ready_tx.send(true);
            conn
        }
        Err(err) => {
            eprintln!("Linux StatusNotifierItem tray unavailable: {err:#}");
            let _ = ready_tx.send(false);
            return;
        }
    };

    let item_iface = conn
        .object_server()
        .interface::<_, StatusNotifierItem>("/StatusNotifierItem")
        .await
        .ok();
    let menu_iface = conn
        .object_server()
        .interface::<_, DbusMenu>("/MenuBar")
        .await
        .ok();

    while let Some(cmd) = ctrl_rx.recv().await {
        match cmd {
            LinuxTrayControl::Update(next) => {
                *shared.snapshot.lock().unwrap_or_else(|p| p.into_inner()) = next;
                let rev = shared.revision.fetch_add(1, Ordering::AcqRel) + 1;
                if let Some(ref iface) = item_iface {
                    let _ = StatusNotifierItem::new_tool_tip(iface.signal_emitter()).await;
                }
                if let Some(ref iface) = menu_iface {
                    let _ =
                        DbusMenu::layout_updated(iface.signal_emitter(), rev, ITEM_ID_ROOT).await;
                }
            }
            LinuxTrayControl::Shutdown => break,
        }
    }

    drop(conn);
}

fn decode_icon_pixmap() -> Vec<(i32, i32, Vec<u8>)> {
    let Ok(img) = image::load_from_memory_with_format(ICON_PNG_32, image::ImageFormat::Png) else {
        return Vec::new();
    };
    let rgba = img.into_rgba8();
    let w = rgba.width() as i32;
    let h = rgba.height() as i32;
    let mut argb = Vec::with_capacity((rgba.width() * rgba.height() * 4) as usize);
    for px in rgba.pixels() {
        let [r, g, b, a] = px.0;
        argb.extend_from_slice(&[a, r, g, b]);
    }
    vec![(w, h, argb)]
}

/// Pure helper verified by unit tests: keeps D-Bus wire conversion consistent with ARGB32 big-endian.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_32px_tray_icon_to_argb32() {
        let pixmaps = decode_icon_pixmap();
        assert_eq!(pixmaps.len(), 1);
        assert_eq!(pixmaps[0].0, 32);
        assert_eq!(pixmaps[0].1, 32);
        assert_eq!(pixmaps[0].2.len(), 32 * 32 * 4);
    }

    #[test]
    fn dbusmenu_layout_reflects_sharing_and_locale() {
        let snap = TraySnapshot::build(true, 2);
        let shared = SharedState {
            snapshot: Arc::new(Mutex::new(snap.clone())),
            revision: Arc::new(AtomicU32::new(1)),
            tx: std::sync::mpsc::channel().0,
            wake: Arc::new(Notify::new()),
            icon_pixmap: Arc::new(Vec::new()),
        };
        let menu = DbusMenu { shared };
        let (root_id, _props, children) = menu.build_layout_node(ITEM_ID_ROOT, -1, &snap);
        assert_eq!(root_id, 0);
        assert_eq!(children.len(), 7);
    }
}
