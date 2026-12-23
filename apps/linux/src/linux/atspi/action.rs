use super::{
    AtspiRef, Connection, Context, ElementOutcome, Face, Result, connect_atspi, element_center,
    get_name, get_role, is_password_role, map_atspi_role, node_proxy, uncached_proxy,
};

type Check<'a> = dyn Fn(Face) -> Result<()> + Sync + 'a;

async fn read_face(conn: &Connection, target: &AtspiRef) -> Result<Face> {
    let role = get_role(conn, target)
        .await
        .map_err(|_| super::StaleElement)?;
    let name = get_name(conn, target)
        .await
        .map_err(|_| super::StaleElement)?;
    Ok(map_atspi_role(role).face(Some(&name)))
}

pub(crate) async fn live_face(address: &str, target: &AtspiRef) -> Result<Face> {
    read_face(&connect_atspi(address).await?, target).await
}

pub(crate) async fn perform_action(
    atspi_address: &str,
    target: &AtspiRef,
    window_origin: (i32, i32),
    action: &str,
    value: Option<&str>,
    check: &Check<'_>,
) -> Result<ElementOutcome> {
    let conn = connect_atspi(atspi_address).await?;
    check(read_face(&conn, target).await?)?;
    match action {
        "read_text" => read_element_text(&conn, target).await,
        "set_value" => {
            let text = value.unwrap_or("");
            set_element_text(&conn, target, text, check).await?;
            Ok(ElementOutcome::Done { note: None })
        }
        "insert_text" => {
            let text = value.unwrap_or("");
            insert_element_text(&conn, target, text, check).await?;
            Ok(ElementOutcome::Done { note: None })
        }
        "focus" => {
            grab_focus(&conn, target, check).await?;
            Ok(ElementOutcome::Done { note: None })
        }
        "right_click" => {
            let (cx, cy) = element_center(&conn, target, window_origin)
                .await
                .context("element has no screen coordinates for right_click")?;
            check(read_face(&conn, target).await?)?;
            Ok(ElementOutcome::ClickAt {
                x: f64::from(cx),
                y: f64::from(cy),
                right: true,
            })
        }
        "press" => {
            if try_do_action(&conn, target, check).await? {
                return Ok(ElementOutcome::Done { note: None });
            }
            let (cx, cy) = element_center(&conn, target, window_origin)
                .await
                .context("element exposes no AT-SPI Action and has no clickable bounds")?;
            check(read_face(&conn, target).await?)?;
            Ok(ElementOutcome::ClickAt {
                x: f64::from(cx),
                y: f64::from(cy),
                right: false,
            })
        }
        other => anyhow::bail!("unsupported element action: {other}"),
    }
}

async fn try_do_action(conn: &Connection, target: &AtspiRef, check: &Check<'_>) -> Result<bool> {
    let Ok(proxy) = uncached_proxy(
        conn,
        target.bus_name.as_str(),
        target.path.as_str(),
        "org.a11y.atspi.Action",
    )
    .await
    else {
        return Ok(false);
    };
    let n: i32 = proxy.get_property("NActions").await.unwrap_or(0);
    if n <= 0 {
        return Ok(false);
    }
    check(read_face(conn, target).await?)?;
    Ok(proxy
        .call::<_, _, bool>("DoAction", &(0_i32,))
        .await
        .unwrap_or(false))
}

async fn grab_focus(conn: &Connection, target: &AtspiRef, check: &Check<'_>) -> Result<()> {
    let proxy = uncached_proxy(
        conn,
        target.bus_name.as_str(),
        target.path.as_str(),
        "org.a11y.atspi.Component",
    )
    .await?;
    check(read_face(conn, target).await?)?;
    let focused: bool = proxy.call("GrabFocus", &()).await?;
    if !focused {
        anyhow::bail!("AT-SPI Component.GrabFocus returned false");
    }
    Ok(())
}

async fn read_element_text(conn: &Connection, target: &AtspiRef) -> Result<ElementOutcome> {
    // Fail closed: never read text or selection unless role lookup succeeds
    // and confirms the element is not a password field.
    let role = get_role(conn, target)
        .await
        .context("failed to verify AT-SPI element role before reading text")?;
    if is_password_role(role) {
        return Ok(ElementOutcome::ReadText {
            text: "(password)".to_string(),
            selected: None,
        });
    }
    let proxy = node_proxy(conn, target, "org.a11y.atspi.Text").await?;
    let count: i32 = proxy.get_property("CharacterCount").await.unwrap_or(0);
    let text = if count > 0 {
        proxy
            .call::<_, _, String>("GetText", &(0_i32, count))
            .await
            .unwrap_or_default()
    } else {
        get_name(conn, target).await.unwrap_or_default()
    };
    let n_sel: i32 = proxy.call("GetNSelections", &()).await.unwrap_or(0);
    let selected = if n_sel > 0
        && let Ok((start, end)) = proxy
            .call::<_, _, (i32, i32)>("GetSelection", &(0_i32,))
            .await
        && end > start
    {
        proxy
            .call::<_, _, String>("GetText", &(start, end))
            .await
            .ok()
    } else {
        None
    };
    Ok(ElementOutcome::ReadText { text, selected })
}

async fn set_element_text(
    conn: &Connection,
    target: &AtspiRef,
    text: &str,
    check: &Check<'_>,
) -> Result<()> {
    let proxy = node_proxy(conn, target, "org.a11y.atspi.EditableText").await?;
    check(read_face(conn, target).await?)?;
    let ok: bool = proxy.call("SetTextContents", &(text,)).await?;
    if !ok {
        anyhow::bail!("AT-SPI EditableText.SetTextContents returned false");
    }
    Ok(())
}

async fn insert_element_text(
    conn: &Connection,
    target: &AtspiRef,
    text: &str,
    check: &Check<'_>,
) -> Result<()> {
    let text_proxy = node_proxy(conn, target, "org.a11y.atspi.Text").await?;
    let caret: i32 = text_proxy.get_property("CaretOffset").await.unwrap_or(0);
    let edit_proxy = node_proxy(conn, target, "org.a11y.atspi.EditableText").await?;
    check(read_face(conn, target).await?)?;
    let len = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
    let ok: bool = edit_proxy.call("InsertText", &(caret, text, len)).await?;
    if !ok {
        anyhow::bail!("AT-SPI EditableText.InsertText returned false");
    }
    Ok(())
}
