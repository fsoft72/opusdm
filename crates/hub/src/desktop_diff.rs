//! Which parts of the desktop settings an Apply really changed, so the GTK
//! side redoes only that work. Re-applying an unchanged part (reloading the
//! compositor, re-laying out the icons) is visible as a
//! flicker of the whole desktop. No GTK, no I/O - fully unit-testable.

use opusdm_ipc::DesktopSettings;

/// One flag per group of settings that is applied as a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DesktopChanges {
    /// Window transparency: the compositor config is rewritten and reloaded.
    pub transparency: bool,
    /// Number of virtual screens.
    pub virtual_screens: bool,
    /// Window snapping on or off.
    pub snap: bool,
    /// Icon size of the desktop icon field.
    pub icon_size: bool,
    /// Grid spacing or gap of the desktop icon field.
    pub grid: bool,
    /// Delay of the icon details box.
    pub icon_info: bool,
    /// Panel edge: moves the panel and the icon area margin.
    pub panel_position: bool,
    /// Minimum width of the window buttons of the panel.
    pub panel_button_min_width: bool,
    /// Folder shown as the desktop.
    pub desktop_dir: bool,
}

impl DesktopChanges {
    /// Whether anything at all changed.
    pub fn any(&self) -> bool {
        *self != DesktopChanges::default()
    }
}

/// Compare the settings last applied (`old`) with the new ones.
pub fn diff(old: &DesktopSettings, new: &DesktopSettings) -> DesktopChanges {
    DesktopChanges {
        transparency: old.transparency_enabled != new.transparency_enabled
            || old.inactive_opacity != new.inactive_opacity
            || old.active_opacity != new.active_opacity,
        virtual_screens: old.virtual_screens != new.virtual_screens,
        snap: old.snap_enabled != new.snap_enabled,
        icon_size: old.icon_size != new.icon_size,
        grid: old.grid_spacing != new.grid_spacing || old.grid_gap != new.grid_gap,
        icon_info: old.icon_info_delay_ms != new.icon_info_delay_ms,
        panel_position: old.panel_position != new.panel_position,
        panel_button_min_width: old.panel_button_min_width != new.panel_button_min_width,
        desktop_dir: old.desktop_dir != new.desktop_dir,
    }
}

/// Whether going from `old` to `new` needs a `reload` of opusdm-compositor:
/// a change of the opacity, snap, wrap or number of desktops (what the
/// compositor reads from `desktop.json`).
pub fn needs_native_reload(old: &DesktopSettings, new: &DesktopSettings) -> bool {
    let c = diff(old, new);
    c.transparency || c.virtual_screens || c.snap || old.wrap_desktops != new.wrap_desktops
}

#[cfg(test)]
mod tests {
    use super::*;
    use opusdm_ipc::PanelPosition;
    use std::path::PathBuf;

    #[test]
    fn identical_settings_change_nothing() {
        let ds = DesktopSettings::default();
        assert!(!diff(&ds, &ds.clone()).any());
    }

    #[test]
    fn only_the_opacity_touches_the_compositor() {
        let old = DesktopSettings::default();
        let new = DesktopSettings { active_opacity: old.active_opacity - 5, ..old.clone() };
        let c = diff(&old, &new);
        assert_eq!(c, DesktopChanges { transparency: true, ..DesktopChanges::default() });
    }

    #[test]
    fn the_panel_edge_moves_the_panel() {
        let old = DesktopSettings { panel_position: PanelPosition::Top, ..DesktopSettings::default() };
        let new = DesktopSettings { panel_position: PanelPosition::Bottom, ..old.clone() };
        assert_eq!(diff(&old, &new), DesktopChanges { panel_position: true, ..DesktopChanges::default() });
    }

    #[test]
    fn the_panel_button_width_is_flagged_alone() {
        let old = DesktopSettings::default();
        let new = DesktopSettings { panel_button_min_width: old.panel_button_min_width + 10, ..old.clone() };
        assert_eq!(diff(&old, &new), DesktopChanges { panel_button_min_width: true, ..DesktopChanges::default() });
    }

    #[test]
    fn icon_field_settings_are_told_apart() {
        let old = DesktopSettings::default();
        let size = DesktopSettings { icon_size: old.icon_size + 8, ..old.clone() };
        assert_eq!(diff(&old, &size), DesktopChanges { icon_size: true, ..DesktopChanges::default() });
        let gap = DesktopSettings { grid_gap: old.grid_gap + 2, ..old.clone() };
        assert_eq!(diff(&old, &gap), DesktopChanges { grid: true, ..DesktopChanges::default() });
    }

    #[test]
    fn the_icon_info_delay_is_flagged_alone() {
        let old = DesktopSettings::default();
        let new = DesktopSettings { icon_info_delay_ms: old.icon_info_delay_ms + 100, ..old.clone() };
        assert_eq!(diff(&old, &new), DesktopChanges { icon_info: true, ..DesktopChanges::default() });
    }

    #[test]
    fn screens_snap_and_folder_are_flagged() {
        let old = DesktopSettings::default();
        let new = DesktopSettings {
            virtual_screens: old.virtual_screens + 1,
            snap_enabled: !old.snap_enabled,
            desktop_dir: Some(PathBuf::from("/tmp/d")),
            ..old.clone()
        };
        let c = diff(&old, &new);
        assert!(c.virtual_screens && c.snap && c.desktop_dir);
        assert!(!c.transparency);
    }

    #[test]
    fn settings_the_desktop_does_not_apply_are_ignored() {
        let old = DesktopSettings::default();
        let new = DesktopSettings { open_lister_at_start: !old.open_lister_at_start, ..old.clone() };
        assert!(!diff(&old, &new).any());
    }

    #[test]
    fn the_native_reload_follows_what_the_compositor_reads() {
        let old = DesktopSettings::default();
        let with = |f: fn(&mut DesktopSettings)| {
            let mut n = old.clone();
            f(&mut n);
            needs_native_reload(&old, &n)
        };
        assert!(with(|d| d.virtual_screens += 1));
        assert!(with(|d| d.inactive_opacity -= 1));
        assert!(with(|d| d.transparency_enabled = !d.transparency_enabled));
        assert!(with(|d| d.snap_enabled = !d.snap_enabled));
        assert!(with(|d| d.wrap_desktops = !d.wrap_desktops), "wrap alone");
        assert!(!with(|d| d.icon_size += 1));
        assert!(!needs_native_reload(&old, &old.clone()));
    }
}
