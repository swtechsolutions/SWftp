//! Settings window, organised in pages (Transfers / Connection / Interface).

use crate::ui::edit_menu::EditMenu;
use egui_phosphor::regular as ic;

use crate::config::{DEFAULT_ASCII_EXTENSIONS, OverwriteAction, ProxyKind, Settings, ThemeChoice, TransferType};

pub enum Outcome {
    Open,
    Save,
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Transfers,
    Connection,
    Interface,
}

impl Page {
    const ALL: [(Page, &'static str, &'static str); 3] =
        [(Page::Transfers, ic::ARROWS_DOWN_UP, "Transfers"), (Page::Connection, ic::PLUGS_CONNECTED, "Connection"), (Page::Interface, ic::LAYOUT, "Interface")];
}

fn page_id() -> egui::Id {
    egui::Id::unique("settings-page")
}

/// Open the settings window on a specific page next time it is shown.
pub fn set_page(ctx: &egui::Context, page: Page) {
    ctx.data_mut(|d| d.insert_temp(page_id(), page));
}

pub fn show(ctx: &egui::Context, s: &mut Settings) -> Outcome {
    let mut out = Outcome::Open;
    let mut open = true;
    let mut page: Page = ctx.data(|d| d.get_temp(page_id())).unwrap_or_default();
    egui::Window::new(format!("{}  Settings", ic::GEAR)).open(&mut open).collapsible(false).resizable(true).default_size([560.0, 540.0]).show(ctx, |ui| {
        ui.horizontal(|ui| {
            for (p, icon, label) in Page::ALL {
                if ui.selectable_label(page == p, format!("{icon}  {label}")).clicked() {
                    page = p;
                }
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().max_height(ui.available_height() - 40.0).auto_shrink([false, true]).show(ui, |ui| match page {
            Page::Transfers => transfers_page(ui, s),
            Page::Connection => connection_page(ui, s),
            Page::Interface => interface_page(ui, s),
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button(format!("{}  Save", ic::CHECK)).clicked() {
                out = Outcome::Save;
            }
            if ui.button("Cancel").clicked() {
                out = Outcome::Cancel;
            }
            if ui.button("Restore defaults").clicked() {
                let recent = std::mem::take(&mut s.recent);
                let proxy_password = std::mem::take(&mut s.proxy_password);
                // The proxy type resets to "None"; the stored password is kept for later.
                *s = Settings { recent, proxy_password, ..Settings::default() };
            }
        });
    });
    ctx.data_mut(|d| d.insert_temp(page_id(), page));
    if !open {
        return Outcome::Cancel;
    }
    out
}

fn transfers_page(ui: &mut egui::Ui, s: &mut Settings) {
    ui.heading("Transfers");
    egui::Grid::new("set-tr").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Maximum simultaneous transfers:");
        ui.add(egui::DragValue::new(&mut s.concurrent_transfers).range(1..=10));
        ui.end_row();
        ui.label("Retries on failure:");
        ui.add(egui::DragValue::new(&mut s.retries).range(0..=10));
        ui.end_row();
        ui.label("When a download target exists:");
        overwrite_combo(ui, "ow-dl", &mut s.default_overwrite_download);
        ui.end_row();
        ui.label("When an upload target exists:");
        overwrite_combo(ui, "ow-ul", &mut s.default_overwrite_upload);
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.preserve_timestamps, "Preserve timestamps of transferred files");
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.follow_symlinks, "Follow symbolic links when downloading folders");
        ui.end_row();
    });
    ui.add_space(6.0);
    exclusions_section(ui, s);
    ui.add_space(6.0);
    ui.heading("FTP transfer type");
    egui::Grid::new("set-type").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Transfer type:");
        egui::ComboBox::from_id_salt("set-ttype").selected_text(s.transfer_type.label()).show_ui(ui, |ui| {
            for t in TransferType::ALL {
                ui.selectable_value(&mut s.transfer_type, t, t.label());
            }
        });
        ui.end_row();
        let auto = s.transfer_type == TransferType::Auto;
        ui.label("ASCII file types:");
        ui.add_enabled(
            auto,
            egui::TextEdit::multiline(&mut s.ascii_extensions)
                .desired_rows(2)
                .desired_width(320.0)
                .hint_text("extensions separated by spaces, e.g. txt html php"),
        )
        .edit_menu()
        .on_hover_text("Files with these extensions are transferred in ASCII mode (line endings converted)");
        ui.end_row();
        ui.label("");
        ui.add_enabled(auto, egui::Checkbox::new(&mut s.ascii_no_extension, "Treat files without an extension as ASCII"));
        ui.end_row();
        ui.label("");
        ui.add_enabled(auto, egui::Checkbox::new(&mut s.ascii_dotfiles, "Treat dotfiles (e.g. .htaccess) as ASCII"));
        ui.end_row();
        ui.label("");
        if ui.add_enabled(auto, egui::Button::new("Reset file types")).clicked() {
            s.ascii_extensions = DEFAULT_ASCII_EXTENSIONS.into();
        }
        ui.end_row();
    });
    ui.weak("Applies to FTP only. ASCII transfers convert line endings and restart instead of resuming.");
    ui.add_space(6.0);
    ui.heading("Speed limits");
    egui::Grid::new("set-speed").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("");
        ui.checkbox(&mut s.speed_limit_enabled, "Enable speed limits");
        ui.end_row();
        ui.label("Download limit (KiB/s, 0 = none):");
        ui.add_enabled(s.speed_limit_enabled, egui::DragValue::new(&mut s.speed_limit_down).range(0..=1_000_000).speed(10));
        ui.end_row();
        ui.label("Upload limit (KiB/s, 0 = none):");
        ui.add_enabled(s.speed_limit_enabled, egui::DragValue::new(&mut s.speed_limit_up).range(0..=1_000_000).speed(10));
        ui.end_row();
    });
}

/// The global exclusion list. The text is kept as typed between frames and re-read from the
/// settings whenever they change underneath it (Restore defaults, reopening the window).
fn exclusions_section(ui: &mut egui::Ui, s: &mut Settings) {
    ui.heading("Exclusions");
    ui.weak(crate::ui::site_manager::EXCLUSIONS_HELP);
    ui.weak("This global list is the starting point for new sites. Each site has its own copy in the Site Manager; saving a change here asks which sites it applies to.");
    let id = egui::Id::unique("settings-exclusions-text");
    let mut text: String = ui.ctx().data(|d| d.get_temp(id)).unwrap_or_default();
    if crate::exclude::parse_lines(&text) != s.exclusions {
        text = s.exclusions.join("\n");
    }
    let r = ui.add(egui::TextEdit::multiline(&mut text).desired_rows(6).desired_width(f32::INFINITY).code_editor()).edit_menu();
    if r.changed() {
        s.exclusions = crate::exclude::parse_lines(&text);
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, text));
}

fn connection_page(ui: &mut egui::Ui, s: &mut Settings) {
    ui.heading("Connection");
    egui::Grid::new("set-conn").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Timeout (seconds):");
        ui.add(egui::DragValue::new(&mut s.timeout_secs).range(5..=600));
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.keepalive, "Send keep-alive commands");
        ui.end_row();
    });
    ui.add_space(6.0);
    ui.heading("Proxy");
    egui::Grid::new("set-proxy").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Proxy type:");
        egui::ComboBox::from_id_salt("set-pkind").selected_text(s.proxy_kind.label()).show_ui(ui, |ui| {
            for k in ProxyKind::ALL {
                ui.selectable_value(&mut s.proxy_kind, k, k.label());
            }
        });
        ui.end_row();
        let on = s.proxy_kind != ProxyKind::None;
        ui.label("Proxy host:");
        ui.horizontal(|ui| {
            ui.add_enabled(on, egui::TextEdit::singleline(&mut s.proxy_host).hint_text("proxy.example.com").desired_width(200.0)).edit_menu();
            ui.label("Port:");
            let mut port = if s.proxy_port == 0 { String::new() } else { s.proxy_port.to_string() };
            let hint = s.proxy_kind.default_port().to_string();
            if ui.add_enabled(on, egui::TextEdit::singleline(&mut port).hint_text(hint).desired_width(56.0)).edit_menu().changed() {
                s.proxy_port = port.trim().parse().unwrap_or(0);
            }
        });
        ui.end_row();
        ui.label("User (optional):");
        ui.add_enabled(on, egui::TextEdit::singleline(&mut s.proxy_user).desired_width(200.0)).edit_menu();
        ui.end_row();
        ui.label("Password:");
        ui.add_enabled(on, egui::TextEdit::singleline(&mut s.proxy_password).password(true).desired_width(200.0))
            .password_menu()
            .on_hover_text("Stored in the Windows Credential Manager / system keyring");
        ui.end_row();
    });
    ui.weak("Used for FTP, SFTP and S3. A site can opt out in the Site Manager (Transfer settings tab). FTP through a proxy always uses passive mode.");
}

fn interface_page(ui: &mut egui::Ui, s: &mut Settings) {
    ui.heading("Interface");
    egui::Grid::new("set-ui").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Theme:");
        ui.horizontal(|ui| {
            ui.radio_value(&mut s.theme, ThemeChoice::Dark, "Dark");
            ui.radio_value(&mut s.theme, ThemeChoice::Light, "Light");
            ui.radio_value(&mut s.theme, ThemeChoice::System, "System");
            ui.radio_value(&mut s.theme, ThemeChoice::Southwest, "Southwest");
        });
        ui.end_row();
        ui.label("Interface scale:");
        ui.add(egui::Slider::new(&mut s.ui_scale, 0.75..=2.0).step_by(0.05));
        ui.end_row();
        ui.label("Graphics renderer:");
        ui.horizontal(|ui| {
            // A saved choice this system doesn't offer (Direct3D 12 copied to a Mac) runs as
            // Automatic, so that's what's shown and highlighted.
            let shown = s.renderer.for_this_os();
            egui::ComboBox::from_id_salt("renderer").selected_text(shown.label()).show_ui(ui, |ui| {
                for &r in crate::config::Renderer::offered() {
                    if ui.selectable_label(shown == r, r.label()).clicked() {
                        s.renderer = r;
                    }
                }
            });
            ui.weak("Applies after a restart");
        })
        .response
        .on_hover_text(if cfg!(target_os = "macos") {
            "Automatic draws with Metal. OpenGL (glow) uses egui's own OpenGL renderer instead."
        } else {
            "Automatic uses a hardware GPU through Direct3D 12 or Vulkan when there is one, then OpenGL (glow) if that is the only hardware option (as in VirtualBox), and otherwise draws on the CPU, which is slow but reliable. In a virtual machine, OpenGL or OpenGL (glow) may be faster, but some virtual display drivers draw only a black window with one or both. If that happens, close SWftp, set \"renderer\" to \"Software\" in settings.json (Help > Open configuration folder) and start it again."
        });
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.dirs_first, "Sort directories before files");
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.show_hidden_local, "Show hidden local files");
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.show_hidden_remote, "Show hidden remote files (dot files)");
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.confirm_delete, "Ask before deleting");
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.delete_to_trash, "Delete local files to the recycle bin");
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut s.check_updates, "Check for updates at startup");
        ui.end_row();
    });
    ui.add_space(6.0);
    ui.heading("File editing");
    egui::Grid::new("set-edit").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Editor for View/Edit:");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut s.external_editor).hint_text("empty = system default (never for scripts)").desired_width(240.0)).edit_menu();
            if ui.button(ic::FOLDER_OPEN).clicked()
                && let Some(p) = rfd::FileDialog::new().set_title("Choose editor").pick_file()
            {
                s.external_editor = p.to_string_lossy().to_string();
            }
        });
        ui.end_row();
    });
}

fn overwrite_combo(ui: &mut egui::Ui, id: &str, v: &mut OverwriteAction) {
    egui::ComboBox::from_id_salt(id).selected_text(v.label()).show_ui(ui, |ui| {
        for a in OverwriteAction::ALL {
            ui.selectable_value(v, a, a.label());
        }
    });
}
