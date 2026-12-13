use gpui::{
    Bounds, Context, Div, ElementId, FontWeight, IntoElement, canvas, div, fill, point, prelude::*,
    px, rgb, size,
};

use super::{
    Command, SettingsAction, SettingsChange, SettingsField, SettingsRemoteIntent, SettingsRemoteQr,
    SettingsRemoteStatus, SettingsWindow,
    layout::{ButtonKind, body, button_bar, column},
};

impl SettingsWindow {
    pub(super) fn remote_intent_available(&self, intent: SettingsRemoteIntent) -> bool {
        use SettingsRemoteIntent::*;
        use SettingsRemoteStatus::*;

        self.model.values.remote_enabled
            && match (&self.model.remote.status, intent) {
                (Stopped | NoInterface | InterfaceUnavailable | BindFailed, Retry) => true,
                (Listening { .. }, RegeneratePairing) => true,
                (Listening { .. }, DisconnectAll) => !self.model.remote.devices.is_empty(),
                (Listening { .. }, DisconnectDevice(id)) => self
                    .model
                    .remote
                    .devices
                    .iter()
                    .any(|device| device.id == id),
                _ => false,
            }
    }

    pub(super) fn remote_access(&self, cx: &mut Context<Self>) -> Div {
        let language = self.language();
        let palette = self.palette;
        let enabled = self.model.values.remote_enabled;
        let status = match (&self.model.remote.status, enabled) {
            (_, false) => language.text("Сервер выключен.", "Server is off."),
            (SettingsRemoteStatus::Stopped, true) => {
                language.text("Сервер остановлен.", "Server is stopped.")
            }
            (SettingsRemoteStatus::Starting, true) => {
                language.text("Сервер запускается…", "Starting the server…")
            }
            (SettingsRemoteStatus::Listening { .. }, true) => language.text(
                "Сервер доступен в локальной сети.",
                "Server is ready on the local network.",
            ),
            (SettingsRemoteStatus::NoInterface, true) => language.text(
                "Нет подходящего сетевого интерфейса.",
                "No usable network interface is available.",
            ),
            (SettingsRemoteStatus::InterfaceUnavailable, true) => language.text(
                "Выбранный интерфейс недоступен. Выберите другой или повторите попытку.",
                "The selected interface is unavailable. Choose another or retry.",
            ),
            (SettingsRemoteStatus::BindFailed, true) => language.text(
                "Не удалось запустить сервер на выбранном интерфейсе.",
                "Couldn’t start the server on the selected interface.",
            ),
        };
        let can_retry = self.remote_intent_available(SettingsRemoteIntent::Retry);
        column()
            .gap_2()
            .child(body(
                palette,
                language.text(
                    "Управляйте Kadr с телефона в той же локальной сети.",
                    "Control Kadr from a phone on the same local network.",
                ),
            ))
            .child(
                div().text_color(rgb(palette.warning)).child(language.text(
                    "Пульт использует HTTP без шифрования. Включайте его только в сети, которой доверяете.",
                    "The remote uses unencrypted HTTP. Enable it only on a network you trust.",
                )),
            )
            .child(self.toggle(
                "remote-enabled",
                enabled,
                self.field_available(SettingsField::RemoteEnabled),
                SettingsChange::RemoteEnabled(!enabled),
                cx,
            ))
            .child(
                div()
                    .text_color(rgb(if can_retry { palette.error } else { palette.muted }))
                    .child(status),
            )
            .when(can_retry, |row| {
                row.child(button_bar().child(self.button(
                    "remote-retry",
                    language.text("Повторить попытку", "Retry"),
                    ButtonKind::Action,
                    true,
                    Command::Remote(SettingsRemoteIntent::Retry),
                    cx,
                )))
            })
    }

    pub(super) fn remote_interfaces(&self, cx: &mut Context<Self>) -> Div {
        let language = self.language();
        let current = self.model.values.remote_interface.as_deref();
        let interfaces = &self.model.remote.interfaces;
        let available = self.field_available(SettingsField::RemoteInterface);
        let automatic = language.text("Автоматически", "Automatic");
        let selected = match current {
            None => automatic.to_owned(),
            Some(key) => interfaces
                .iter()
                .find(|entry| entry.key == key)
                .map_or_else(
                    || {
                        crate::localized_format!(
                            language,
                            "Сохранённый интерфейс · {key}",
                            "Saved interface · {key}"
                        )
                    },
                    |entry| format!("{} · {}", entry.name, entry.address),
                ),
        };
        let disclosure = if self.remote_interfaces_open {
            "▴"
        } else {
            "▾"
        };
        let selected = format!("{selected} {disclosure}");
        column()
            .gap_2()
            .child(button_bar().child(self.button(
                "remote-interface-selector",
                selected,
                ButtonKind::Action,
                available,
                Command::ToggleRemoteInterfaces,
                cx,
            )))
            .when(self.remote_interfaces_open, |row| {
                row.child(
                    column()
                        .gap_1()
                        .child(self.button(
                            "remote-interface-auto",
                            automatic,
                            ButtonKind::Choice(current.is_none()),
                            available,
                            Command::Change(SettingsChange::RemoteInterface(None)),
                            cx,
                        ))
                        .children(interfaces.iter().map(|interface| {
                            self.button(
                                ElementId::Name(
                                    format!("remote-interface-{}", interface.key).into(),
                                ),
                                format!("{} · {}", interface.name, interface.address),
                                ButtonKind::Choice(current == Some(interface.key.as_str())),
                                available,
                                Command::Change(SettingsChange::RemoteInterface(Some(
                                    interface.key.clone(),
                                ))),
                                cx,
                            )
                        })),
                )
            })
    }

    pub(super) fn remote_pairing(&self, cx: &mut Context<Self>) -> Div {
        let language = self.language();
        let palette = self.palette;
        let SettingsRemoteStatus::Listening { address } = &self.model.remote.status else {
            return self.remote_server_required();
        };
        if !self.model.values.remote_enabled {
            return self.remote_server_required();
        }
        let pairing = self.model.remote.pairing.as_ref();
        column()
            .gap_2()
            .child(body(palette, address.clone()))
            .child(self.actions(&[(
                "copy-remote-address",
                language.text("Скопировать адрес", "Copy address"),
                SettingsAction::CopyRemoteAddress,
            )], cx))
            .child(body(
                palette,
                language.text(
                    "Если адрес не открывается, проверьте, что телефон и компьютер в одной локальной сети, а брандмауэр разрешает входящие подключения к Kadr.",
                    "If the address won’t open, check that both devices are on the same local network and that the desktop firewall allows incoming connections to Kadr.",
                ),
            ))
            .when_some(pairing, |row, pairing| {
                row.child(body(palette, language.text(
                    "Отсканируйте QR-код камерой телефона или откройте адрес в браузере телефона и введите PIN.",
                    "Scan the QR code with your phone camera or open the address in your phone browser and enter the PIN.",
                )))
                .children(qr_code(&pairing.qr))
                .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).child(
                    crate::localized_format!(language, "PIN · {}", "PIN · {}", pairing.pin),
                ))
            })
            .when(pairing.is_none(), |row| {
                row.child(body(palette, language.text(
                    "Создайте код, чтобы подключить ещё один пульт.",
                    "Generate a code to pair another remote.",
                )))
            })
            .child(button_bar().child(self.button(
                "remote-regenerate-pairing",
                if pairing.is_some() {
                    language.text("Обновить код", "Regenerate code")
                } else {
                    language.text("Создать код", "Generate code")
                },
                ButtonKind::Action,
                true,
                Command::Remote(SettingsRemoteIntent::RegeneratePairing),
                cx,
            )))
    }

    pub(super) fn remote_devices(&self, cx: &mut Context<Self>) -> Div {
        let language = self.language();
        let palette = self.palette;
        if !self.model.values.remote_enabled
            || !matches!(
                self.model.remote.status,
                SettingsRemoteStatus::Listening { .. }
            )
        {
            return self.remote_server_required();
        }
        let devices = &self.model.remote.devices;
        if devices.is_empty() {
            return body(
                palette,
                language.text("Устройств пока нет.", "No devices are paired."),
            );
        }
        column()
            .gap_2()
            .children(devices.iter().map(|device| {
                button_bar()
                    .items_center()
                    .justify_between()
                    .child(
                        column().child(div().child(device.name.clone())).child(
                            div()
                                .text_color(rgb(if device.connected {
                                    palette.accent
                                } else {
                                    palette.muted
                                }))
                                .child(if device.connected {
                                    language.text("На связи", "Connected")
                                } else {
                                    language.text("Не в сети", "Offline")
                                }),
                        ),
                    )
                    .child(self.button(
                        ElementId::Name(format!("remote-disconnect-{}", device.id).into()),
                        language.text("Отключить", "Disconnect"),
                        ButtonKind::Action,
                        true,
                        Command::Remote(SettingsRemoteIntent::DisconnectDevice(device.id)),
                        cx,
                    ))
            }))
            .child(button_bar().child(self.button(
                "remote-disconnect-all",
                language.text("Отключить все устройства", "Disconnect all devices"),
                ButtonKind::Action,
                true,
                Command::Remote(SettingsRemoteIntent::DisconnectAll),
                cx,
            )))
    }

    fn remote_server_required(&self) -> Div {
        body(
            self.palette,
            self.language().text(
                "Доступно после запуска сервера.",
                "Available once the server is running.",
            ),
        )
    }
}

fn qr_code(qr: &SettingsRemoteQr) -> Option<impl IntoElement> {
    const SIDE: f32 = 188.;
    const QUIET_ZONE: usize = 4;
    let modules = qr.size;
    if !(21..=177).contains(&modules) || qr.modules.len() != modules * modules {
        return None;
    }
    let data = qr.modules.clone();
    let cell = (SIDE / (modules + 2 * QUIET_ZONE) as f32).floor();
    let padding = (SIDE - cell * modules as f32) / 2.;
    Some(
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                window.paint_quad(fill(bounds, rgb(0xffffff)));
                let origin = bounds.origin + point(px(padding), px(padding));
                for (y, row) in data.chunks_exact(modules).enumerate() {
                    for (x, &dark) in row.iter().enumerate() {
                        if dark {
                            let offset = point(px(x as f32 * cell), px(y as f32 * cell));
                            window.paint_quad(fill(
                                Bounds::new(origin + offset, size(px(cell), px(cell))),
                                rgb(0x000000),
                            ));
                        }
                    }
                }
            },
        )
        .size(px(SIDE)),
    )
}
