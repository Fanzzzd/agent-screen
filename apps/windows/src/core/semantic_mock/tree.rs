//! The controls of the sample window.

use crate::win::ccd::ScreenRect;
use crate::win::uia::{UiaNode, UiaPatterns};

pub(crate) fn sample_uia_tree() -> UiaNode {
    UiaNode {
        runtime_id: vec![1, 0],
        control_type: 50032,
        name: "Sample App".into(),
        value: None,
        bounds: Some(ScreenRect::new(2600, -1000, 1000, 700)),
        enabled: true,
        focused: false,
        is_password: false,
        selected: None,
        patterns: UiaPatterns::default(),
        children: vec![
            UiaNode {
                runtime_id: vec![1, 1],
                control_type: 50000,
                name: "Submit".into(),
                value: None,
                bounds: Some(ScreenRect::new(2660, -940, 80, 30)),
                enabled: true,
                focused: false,
                is_password: false,
                selected: None,
                patterns: UiaPatterns {
                    invoke: true,
                    ..UiaPatterns::default()
                },
                children: vec![],
            },
            UiaNode {
                runtime_id: vec![1, 2],
                control_type: 50025,
                name: "CanvasTile".into(),
                value: None,
                bounds: Some(ScreenRect::new(2800, -900, 100, 40)),
                enabled: true,
                focused: false,
                is_password: false,
                selected: None,
                patterns: UiaPatterns::default(),
                children: vec![],
            },
            UiaNode {
                runtime_id: vec![1, 3],
                control_type: 50004,
                name: "Notes".into(),
                value: Some("hello notes".into()),
                bounds: Some(ScreenRect::new(2660, -860, 300, 40)),
                enabled: true,
                focused: true,
                is_password: false,
                selected: None,
                patterns: UiaPatterns {
                    value: true,
                    text: true,
                    ..UiaPatterns::default()
                },
                children: vec![],
            },
            UiaNode {
                runtime_id: vec![1, 4],
                control_type: 50004,
                name: "Password".into(),
                value: Some("topsecret".into()),
                bounds: Some(ScreenRect::new(2660, -800, 200, 30)),
                enabled: true,
                focused: false,
                is_password: true,
                selected: None,
                patterns: UiaPatterns {
                    value: true,
                    ..UiaPatterns::default()
                },
                children: vec![],
            },
            UiaNode {
                runtime_id: vec![1, 5],
                control_type: 50015,
                name: "Volume".into(),
                value: Some("50".into()),
                bounds: Some(ScreenRect::new(2660, -740, 200, 24)),
                enabled: true,
                focused: false,
                is_password: false,
                selected: None,
                patterns: UiaPatterns::default(),
                children: vec![],
            },
        ],
    }
}
