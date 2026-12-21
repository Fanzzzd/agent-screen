//! The Displays Window's state as JSON, for `debugDisplaysState` and the
//! debug state of the Displays surface.

use super::{Applied, Displays};
use crate::mac::uc::Snapshot;
use agent_screen_model::inventory::Class;
use agent_screen_model::model::Rect;
use agent_screen_model::uc::{self, Diagnosis};

/// The snapshot as JSON: classes, tiles and the diagnosis, in English.
pub(crate) fn snapshot_json(s: &Snapshot) -> serde_json::Value {
    let rect = |r: &Rect| serde_json::json!([r.x, r.y, r.width, r.height]);
    let classes: Vec<_> = s
        .inventory
        .displays
        .iter()
        .map(|d| {
            let (vendor, model) = crate::mac::cg::vendor_model(d.id);
            serde_json::json!({
                "id": d.id,
                "class": d.class.as_str(),
                "vendor": vendor,
                "model": model,
                "active": d.active,
                "bounds": rect(&d.bounds),
            })
        })
        .collect();
    let tiles: Vec<_> = s
        .inventory
        .ui_tiles()
        .iter()
        .map(|t| {
            let (vendor, model) = crate::mac::cg::vendor_model(t.display.id());
            serde_json::json!({
                "id": t.display.id(),
                "members": t.names.len(),
                "main": t.main,
                "vendor": vendor,
                "model": model,
                "bounds": rect(&t.bounds),
            })
        })
        .collect();
    let counts: serde_json::Map<String, serde_json::Value> = Class::ALL
        .iter()
        .map(|c| (c.as_str().to_string(), s.inventory.count(*c).into()))
        .collect();
    serde_json::json!({
        "classes": classes,
        "counts": counts,
        "hidden": s.inventory.hidden_count(),
        "tiles": tiles,
        "diagnosis": s.diagnoses.iter().map(|d| d.line(&s.inventory)).collect::<Vec<_>>(),
        "fix": s.diagnoses.iter().any(Diagnosis::needs_fix),
        "recommended": uc::recommended_side(&s.diagnoses).map(agent_screen_model::arrangement::Side::as_str),
    })
}

impl Displays {
    /// What the window shows and holds, for `debugDisplaysState`.
    pub(crate) fn debug_state(&self) -> serde_json::Value {
        let mut state = match &self.snapshot {
            Some(s) => snapshot_json(s),
            None => serde_json::json!({}),
        };
        let park = self.park();
        let rect = |r: &Rect| serde_json::json!([r.x, r.y, r.width, r.height]);
        state["window"] = serde_json::json!({
            "open": true,
            "preview": self.source.example(),
            "source": self.source.as_str(),
            "fix": self.fix,
            "reads": self.reads,
            "desktopPreviews": self.pictures.len(),
            "lines": self.lines(park),
            "buttons": self.buttons(park).iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "arrangeButtons": self.arrange_buttons().iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "arrange": {
                "arrangeable": self.draft.arrangeable(),
                "tiles": self.draft.tiles().iter().map(|t| serde_json::json!({
                    "id": t.id,
                    "bounds": rect(&t.rect),
                    "main": t.id == self.draft.main(),
                })).collect::<Vec<_>>(),
                "main": self.draft.main(),
                "selected": self.selected,
                "targets": self.targets().iter().map(rect).collect::<Vec<_>>(),
                "changed": self.draft.changed(),
                "moves": self.draft.moves().iter().map(|(id, (x, y))| serde_json::json!([id, x, y])).collect::<Vec<_>>(),
                "valid": agent_screen_model::display_drag::valid(&self.draft.applied()),
                "applying": self.applying,
                "applies": self.applies,
                "applied": match &self.applied {
                    None => serde_json::Value::Null,
                    Some(Applied::Done) => "done".into(),
                    Some(Applied::Failed(_)) => "failed".into(),
                },
            },
            "park": {
                "mode": park.0.mode.as_str(),
                "side": park.0.side.as_str(),
                "recommended": park.1.map(agent_screen_model::arrangement::Side::as_str),
                "offer": self.park_offer(park).map(agent_screen_model::arrangement::Side::as_str),
            },
        });
        state
    }
}
