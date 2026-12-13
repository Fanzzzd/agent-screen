//! Phone fixtures shared by the phone module tests.

use crate::model::Owner;
use crate::phone::PhoneInfo;
use crate::phone::PhonePlatform;
use crate::phone::PhoneRoute;
use crate::phone::PhoneSession;
use crate::phone::Phones;
use crate::phone::android_id;

pub(crate) fn session(
    id: &str,
    name: &str,
    platform: PhonePlatform,
    available: bool,
) -> PhoneSession {
    PhoneSession::new(PhoneInfo {
        id: id.into(),
        platform,
        route: PhoneRoute::default_for(platform, id),
        name: name.into(),
        serial: id.into(),
        os_version: None,
        screen_size: (1080, 2400),
        available,
        status_note: None,
        is_physical: true,
    })
}

pub(crate) fn mirroring(name: &str, available: bool) -> PhoneSession {
    session(
        "ios-mirror:default",
        name,
        PhonePlatform::IphoneMirroring,
        available,
    )
}

pub(crate) fn registry(list: &[&PhoneSession]) -> Phones {
    let mut phones = Phones::default();
    phones.sync(list.iter().map(|p| p.info.clone()).collect());
    for p in list {
        if let Some(owner) = &p.owner {
            phones.get_mut(&p.info.id).unwrap().owner = Some(owner.clone());
        }
    }
    phones
}

pub(crate) fn shown_ids(phones: &Phones) -> Vec<String> {
    phones.shown().iter().map(|p| p.info.id.clone()).collect()
}

pub(crate) fn owner(session: &str, client: &str, conn: u64) -> Owner {
    Owner {
        session_key: session.into(),
        client: client.into(),
        title: "Mobile test".into(),
        connection: conn,
    }
}

pub(crate) fn android_phone(serial: &str, physical: bool) -> PhoneInfo {
    PhoneInfo {
        id: android_id(serial),
        platform: PhonePlatform::Android,
        route: PhoneRoute::Adb,
        name: if physical {
            "Pixel 9"
        } else {
            "Android Emulator"
        }
        .into(),
        serial: serial.into(),
        os_version: Some("15".into()),
        screen_size: (1080, 2400),
        available: true,
        status_note: None,
        is_physical: physical,
    }
}
