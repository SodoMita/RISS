use super::{
    icons::{bar_icon_button, BarIcon},
    Palette, RissApp, Screen,
};
use eframe::egui::{self, Color32, CornerRadius, FontId, Stroke};

impl RissApp {
    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        let back_pressed = ctx
            .input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::BrowserBack));
        if self.screen == Screen::Settings {
            if back_pressed {
                self.screen = Screen::Launcher;
            }
            return;
        }
        if self.screen == Screen::Favorites {
            // Escape/Back leaves the tag editor open on the first press, then goes
            // back to wherever the favorites manager was opened from.
            if back_pressed {
                if self.editing_tags.is_some() {
                    self.editing_tags = None;
                } else {
                    self.close_favorites_manager();
                }
            }
            return;
        }
        if back_pressed {
            if !self.query.is_empty() {
                self.query.clear();
            } else {
                self.show_all_apps = false;
                self.show_hidden = false;
            }
            self.update_results();
        }
        // The list stacks from the bottom (best match lowest), so Up walks
        // towards worse matches and Down back towards the best one.
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
            let next = self.selected_index.saturating_sub(1);
            if next != self.selected_index {
                self.selected_index = next;
                self.scroll_selection = true;
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) && !self.results.is_empty() {
            let next = (self.selected_index + 1).min(self.results.len() - 1);
            if next != self.selected_index {
                self.selected_index = next;
                self.scroll_selection = true;
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Enter)) && !self.results.is_empty() {
            self.activate(self.selected_index);
        }
    }

    pub(super) fn show_search_bar(&mut self, ui: &mut egui::Ui, p: Palette) {
        let rounded = if self.settings.enabled("pref-rounded-bars") {
            24
        } else {
            5
        };
        let transparent = self.settings.enabled("transparent-search");
        let all_apps = self.show_all_apps;
        // All-apps mode copies KISS's "kiss bar" (`main_kissbar.xml` +
        // `rounded_kiss_bar.xml`): solid `?attr/colorPrimary` fill, no
        // outline, white glyphs. The ring's center dot is shown only in this
        // all-apps mode.
        let bar_fill = if all_apps {
            p.accent
        } else if transparent {
            Color32::TRANSPARENT
        } else {
            p.surface
        };
        let border = if all_apps {
            Color32::TRANSPARENT
        } else {
            p.border
        };
        egui::Frame::NONE
            .fill(bar_fill)
            .corner_radius(CornerRadius::same(rounded))
            .stroke(Stroke::new(1.0_f32, border))
            // "Large search bar" makes the bar itself taller. It used to
            // grow only the panel around it, i.e. add 20pt of blank space
            // above the bar (#78).
            .inner_margin(egui::Margin::symmetric(
                8,
                if self.settings.enabled("large-search-bar") {
                    15
                } else {
                    5
                },
            ))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // KISS layout (`main.xml` + `InterfaceTweaks`): the
                    // launcher circle is accent-tinted; settings/clear use
                    // the search (text) color, or the accent color when the
                    // search bar is transparent. All-apps mode overrides all
                    // of it with the white-on-accent "kiss bar" palette.
                    let swap = self.settings.enabled("pref-swap-kiss-button-with-menu");
                    let show_glyph = !self.settings.enabled("pref-hide-circle");
                    let kiss_color = if all_apps { Color32::WHITE } else { p.accent };
                    let menu_color = if all_apps {
                        Color32::WHITE
                    } else if transparent {
                        p.accent
                    } else {
                        p.text
                    };
                    let kiss_tooltip = if all_apps { "History" } else { "All apps" };
                    let kiss = (BarIcon::Kiss, kiss_tooltip);
                    let (left_icon, left_tooltip) = if swap {
                        (BarIcon::Cog, "Settings")
                    } else {
                        kiss
                    };
                    let left_color = if left_icon == BarIcon::Kiss {
                        kiss_color
                    } else {
                        menu_color
                    };
                    let left_response = bar_icon_button(
                        ui,
                        left_icon,
                        left_color,
                        left_tooltip,
                        show_glyph,
                        all_apps,
                    );
                    if left_response.clicked() {
                        if swap {
                            self.screen = Screen::Settings;
                        } else {
                            self.show_all_apps = !self.show_all_apps;
                            self.show_hidden = false;
                            self.update_results();
                        }
                    }
                    let hint = if self.settings.enabled("pref-hide-search-bar-hint") {
                        ""
                    } else {
                        // KISS `ui_search_hint`: "Search apps, contacts, …".
                        "Search apps, settings, …"
                    };
                    // White typed text and hint on the accent-filled bar
                    // (`weak_text_color` derives from this override too).
                    if all_apps {
                        ui.visuals_mut().override_text_color = Some(Color32::WHITE);
                    }
                    // `desired_width` excludes the field's own margin, so
                    // that comes off too, with the 52pt the right button
                    // takes; otherwise the row overflows by 8pt and the bar
                    // ends 2pt from the screen edge instead of 10.
                    let field_margin = egui::Margin::symmetric(4, 2);
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.query)
                            .id(egui::Id::new("riss-search"))
                            .hint_text(hint)
                            .font(FontId::proportional(17.0))
                            .margin(field_margin)
                            .desired_width(
                                (ui.available_width() - 52.0 - field_margin.sum().x).max(40.0),
                            )
                            .frame(false),
                    );
                    if response.changed() {
                        self.show_all_apps = false;
                        self.show_hidden = false;
                        self.update_results();
                    }
                    // KISS swaps the settings button for a clear (X) button
                    // while a query is typed.
                    let (right_icon, right_tooltip) = if !self.query.is_empty() {
                        (BarIcon::Clear, "Clear")
                    } else if swap {
                        kiss
                    } else {
                        (BarIcon::Cog, "Settings")
                    };
                    let right_color = if right_icon == BarIcon::Kiss {
                        kiss_color
                    } else {
                        menu_color
                    };
                    let right_response = bar_icon_button(
                        ui,
                        right_icon,
                        right_color,
                        right_tooltip,
                        show_glyph,
                        all_apps,
                    );
                    if right_response.clicked() {
                        if !self.query.is_empty() {
                            self.query.clear();
                            self.update_results();
                        } else if swap {
                            self.show_all_apps = !self.show_all_apps;
                            self.show_hidden = false;
                            self.update_results();
                        } else {
                            self.screen = Screen::Settings;
                        }
                    }
                })
            });
    }
}
