//! Pure physical-screen selection and disambiguation for `use_display`
//! (ADR 0032).

use crate::model::DisplayId;
#[cfg(not(test))]
use crate::prelude::*;

/// Metadata for one active physical screen (excluding virtual Agent Displays
/// and `AeroSpace`'s closet).
#[derive(Clone, Debug, PartialEq)]
pub struct PhysicalScreen {
    pub id: DisplayId,
    pub name: String,
    pub is_main: bool,
    pub width: f64,
    pub height: f64,
    pub attached: bool,
}

/// Caller's target selector for `use_display`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selector {
    pub screen: Option<String>,
    pub screen_id: Option<DisplayId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectError {
    NoScreens,
    BothSelectors,
    NotFound(String),
    Ambiguous(String),
}

impl SelectError {
    pub fn message(&self) -> String {
        match self {
            Self::NoScreens => "no active physical screen found".into(),
            Self::BothSelectors => "pass either screen or screen_id, not both".into(),
            Self::NotFound(msg) | Self::Ambiguous(msg) => msg.clone(),
        }
    }

    pub fn is_invalid(&self) -> bool {
        matches!(self, Self::BothSelectors | Self::Ambiguous(_))
    }
}

pub fn format_available(screens: &[PhysicalScreen]) -> String {
    screens
        .iter()
        .map(|s| {
            let main = if s.is_main { " (main)" } else { "" };
            format!("{} [screen_id={}{main}]", s.name, s.id)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Select one physical screen from `screens` according to `selector`.
///
/// Precedence:
/// 1. Passing both `screen` and `screen_id` is rejected.
/// 2. `screen_id` matches by exact numeric ID.
/// 3. `screen` empty or `"main"` (case-insensitive) picks the main screen.
/// 4. Exact case-insensitive name match wins before substring matching.
/// 5. A single case-insensitive substring match succeeds; >1 returns
///    `Ambiguous` naming `screen_id`.
pub fn select<'a>(
    screens: &'a [PhysicalScreen],
    selector: &Selector,
) -> Result<&'a PhysicalScreen, SelectError> {
    if screens.is_empty() {
        return Err(SelectError::NoScreens);
    }
    if selector.screen.is_some() && selector.screen_id.is_some() {
        return Err(SelectError::BothSelectors);
    }
    if let Some(want) = selector.screen_id {
        return screens.iter().find(|s| s.id == want).ok_or_else(|| {
            SelectError::NotFound(format!(
                "no physical screen with screen_id {want}. Available screens: {}",
                format_available(screens)
            ))
        });
    }
    let pick_main = || screens.iter().find(|s| s.is_main).unwrap_or(&screens[0]);
    let Some(raw) = selector.screen.as_deref() else {
        return Ok(pick_main());
    };
    let q = raw.trim();
    if q.is_empty() || q.eq_ignore_ascii_case("main") {
        return Ok(pick_main());
    }
    let exact: Vec<&PhysicalScreen> = screens
        .iter()
        .filter(|s| s.name.eq_ignore_ascii_case(q))
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    let ql = q.to_lowercase();
    let matches: Vec<&PhysicalScreen> = screens
        .iter()
        .filter(|s| s.name.to_lowercase().contains(&ql))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(SelectError::NotFound(format!(
            "no physical screen matching \"{q}\". Available screens: {}",
            format_available(screens)
        ))),
        _ => Err(SelectError::Ambiguous(format!(
            "\"{q}\" matches more than one physical screen; pass screen_id instead. Available screens: {}",
            format_available(screens)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_screens() -> Vec<PhysicalScreen> {
        vec![
            PhysicalScreen {
                id: 1,
                name: "Built-in Retina Display".into(),
                is_main: true,
                width: 1512.0,
                height: 982.0,
                attached: false,
            },
            PhysicalScreen {
                id: 2,
                name: "Studio Display".into(),
                is_main: false,
                width: 2560.0,
                height: 1440.0,
                attached: false,
            },
            PhysicalScreen {
                id: 3,
                name: "DELL U2720Q Display".into(),
                is_main: false,
                width: 1920.0,
                height: 1080.0,
                attached: true,
            },
        ]
    }

    #[test]
    fn defaults_and_main_pick_the_main_screen() {
        let screens = sample_screens();
        assert_eq!(select(&screens, &Selector::default()).unwrap().id, 1);
        assert_eq!(
            select(
                &screens,
                &Selector {
                    screen: Some("MAIN".into()),
                    screen_id: None
                }
            )
            .unwrap()
            .id,
            1
        );
    }

    #[test]
    fn rejects_both_selectors_simultaneously() {
        let screens = sample_screens();
        assert_eq!(
            select(
                &screens,
                &Selector {
                    screen: Some("Studio".into()),
                    screen_id: Some(2),
                }
            ),
            Err(SelectError::BothSelectors)
        );
    }

    #[test]
    fn resolves_by_exact_id_substring_and_reports_ambiguity() {
        let screens = sample_screens();
        assert_eq!(
            select(
                &screens,
                &Selector {
                    screen: None,
                    screen_id: Some(3)
                }
            )
            .unwrap()
            .id,
            3
        );
        assert_eq!(
            select(
                &screens,
                &Selector {
                    screen: Some("dell".into()),
                    screen_id: None
                }
            )
            .unwrap()
            .id,
            3
        );
        let amb = select(
            &screens,
            &Selector {
                screen: Some("Display".into()),
                screen_id: None,
            },
        )
        .unwrap_err();
        assert!(matches!(amb, SelectError::Ambiguous(_)));
        assert!(amb.message().contains("screen_id"));
        let missing = select(
            &screens,
            &Selector {
                screen: Some("Nonexistent".into()),
                screen_id: None,
            },
        )
        .unwrap_err();
        assert!(matches!(missing, SelectError::NotFound(_)));
        assert!(missing.message().contains("Studio Display"));
    }
}
