use super::{
    AtspiRef, Connection, Context, ElementOutcome, Face, MAX_ANCESTORS, Placed, Rect, Result,
    StaleElement, SwayWindow, belongs, connect_atspi, find_window_accessible, get_bounds, get_name,
    get_parent, get_role, gone, hides_overflow, is_password_role, map_atspi_role, node_proxy,
    patience::{LOOK, call_timed_out, heard, is_error, said, unsupported, within},
};
use crate::linux::elements::Outgoing;
use std::pin::Pin;

const TEXT: &str = "org.a11y.atspi.Text";

/// The last look before an action goes out: whether the element, with the
/// face it has now, may still be acted on. It also counts the action as on
/// its way, if that may show another view.
type Go<'a> = dyn Fn(Face) -> Going<'a> + Sync + 'a;
type Going<'a> = Pin<Box<dyn Future<Output = Result<Option<Outgoing>>> + Send + 'a>>;

/// A numbered element of one window, asked anew each time.
#[derive(Clone)]
pub(crate) struct LiveElement {
    conn: Connection,
    target: AtspiRef,
    /// The AT-SPI2 root of its window.
    frame: AtspiRef,
}

impl LiveElement {
    pub(crate) async fn find(
        atspi_address: &str,
        window: &SwayWindow,
        target: AtspiRef,
    ) -> Result<Self> {
        let conn = connect_atspi(atspi_address).await?;
        let frame = find_window_accessible(&conn, window)
            .await?
            .ok_or(StaleElement)?;
        Ok(Self {
            conn,
            target,
            frame,
        })
    }

    /// The element's face, while it is in its window.
    pub(crate) async fn face(&self) -> Result<Face> {
        belongs(&self.conn, &self.target, &self.frame).await?;
        let role = get_role(&self.conn, &self.target)
            .await
            .map_err(|why| gone(&why))?;
        let name = get_name(&self.conn, &self.target)
            .await
            .map_err(|why| gone(&why))?;
        Ok(map_atspi_role(role).face(Some(&name)))
    }

    /// Its center in compositor pixels, in a window whose content is at
    /// `window_origin`.
    pub(crate) async fn center(&self, window_origin: (i32, i32)) -> Result<(f64, f64)> {
        let (cx, cy, _, _) = get_bounds(&self.conn, &self.target, window_origin, 1.0)
            .await
            .context("the element has no place on the screen to click")?;
        Ok((f64::from(cx), f64::from(cy)))
    }

    /// The element's place, inside every list and scroll pane around it.
    async fn placed(&self, window_origin: (i32, i32)) -> Result<Placed> {
        let frame = async |node: &AtspiRef| {
            let (cx, cy, width, height) = get_bounds(&self.conn, node, window_origin, 1.0).await?;
            let [cx, cy, width, height] = [cx, cy, width, height].map(f64::from);
            Some(Rect::new(
                cx - width / 2.0,
                cy - height / 2.0,
                width,
                height,
            ))
        };
        let whole = frame(&self.target).await.and_then(Placed::new);
        let mut placed = whole.context(Placed::NOWHERE)?;
        let mut at = self.target.clone();
        for _ in 0..MAX_ANCESTORS {
            if at == self.frame {
                return Ok(placed);
            }
            at = get_parent(&self.conn, &at)
                .await
                .map_err(|why| gone(&why))?;
            let role = get_role(&self.conn, &at).await.map_err(|why| gone(&why))?;
            if hides_overflow(role)
                && let Some(clip) = frame(&at).await
            {
                placed = placed.inside(clip);
            }
        }
        Err(StaleElement.into())
    }

    pub(crate) async fn perform(
        &self,
        action: &str,
        value: Option<&str>,
        window_origin: (i32, i32),
        go: &Go<'_>,
    ) -> Result<ElementOutcome> {
        match action {
            "locate" => {
                go(self.face().await?).await?;
                let placed = within(LOOK, self.placed(window_origin)).await?;
                return Ok(ElementOutcome::Located(placed));
            }
            "read_text" => {
                go(self.face().await?).await?;
                return within(LOOK, read_element_text(&self.conn, &self.target)).await;
            }
            "set_value" => self.set_text(required(action, value)?, go).await?,
            "insert_text" => self.insert_text(required(action, value)?, go).await?,
            "focus" => self.grab_focus(go).await?,
            "press" => {
                if !self.do_action(go).await? {
                    return Ok(ElementOutcome::Click { right: false });
                }
            }
            "right_click" => return Ok(ElementOutcome::Click { right: true }),
            other => anyhow::bail!("unsupported element action: {other}"),
        }
        Ok(ElementOutcome::Done { note: None })
    }

    async fn proxy<'a>(&'a self, iface: &'a str) -> Result<zbus::Proxy<'a>> {
        node_proxy(&self.conn, &self.target, iface).await
    }

    /// Whether the element took its own action. One without any takes a click.
    async fn do_action(&self, go: &Go<'_>) -> Result<bool> {
        let proxy = self.proxy("org.a11y.atspi.Action").await?;
        // GTK 3, Firefox and Electron answer with a plain failure where an
        // element has no actions. Nothing went out yet, so a click is safe.
        let n: i32 = match proxy.get_property("NActions").await {
            Err(why) if !call_timed_out(&why) => 0,
            n => n.map_err(|why| heard(why.into()))?,
        };
        if n <= 0 {
            return Ok(false);
        }
        let out = go(self.face().await?).await?;
        // A click after an unclear answer could press it twice.
        let pressed = confirmed("press", proxy.call("DoAction", &(0_i32,)).await)?;
        if !pressed && let Some(out) = out {
            out.withdraw();
        }
        Ok(pressed)
    }

    async fn grab_focus(&self, go: &Go<'_>) -> Result<()> {
        let proxy = self.proxy("org.a11y.atspi.Component").await?;
        let _out = go(self.face().await?).await?;
        if !confirmed("focus", proxy.call("GrabFocus", &()).await)? {
            anyhow::bail!("AT-SPI Component.GrabFocus returned false");
        }
        Ok(())
    }

    async fn set_text(&self, text: &str, go: &Go<'_>) -> Result<()> {
        let proxy = self.proxy("org.a11y.atspi.EditableText").await?;
        let _out = go(self.face().await?).await?;
        if !confirmed("set_value", proxy.call("SetTextContents", &(text,)).await)? {
            anyhow::bail!("AT-SPI EditableText.SetTextContents returned false");
        }
        Ok(())
    }

    async fn insert_text(&self, text: &str, go: &Go<'_>) -> Result<()> {
        let text_proxy = self.proxy(TEXT).await?;
        let caret: i32 = said(text_proxy.get_property("CaretOffset").await)?.unwrap_or(0);
        let edit_proxy = self.proxy("org.a11y.atspi.EditableText").await?;
        let len = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
        let _out = go(self.face().await?).await?;
        let sent = edit_proxy.call("InsertText", &(caret, text, len)).await;
        if !confirmed("insert_text", sent)? {
            anyhow::bail!("AT-SPI EditableText.InsertText returned false");
        }
        Ok(())
    }
}

/// The app's answer to an `action` that went out. Without one the action may
/// have run, so the caller must neither repeat it nor stand in for it.
fn confirmed(action: &str, answer: zbus::Result<bool>) -> Result<bool> {
    answer.map_err(|why| {
        anyhow::anyhow!(
            "{action} was sent, but the app did not confirm it ({why}). It may have run: check with get_window_state before trying again."
        )
    })
}

/// The text an edit writes. Without one, an edit would clear the field.
fn required<'a>(action: &str, value: Option<&'a str>) -> Result<&'a str> {
    value.with_context(|| format!("value is required for {action}"))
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
    let proxy = node_proxy(conn, target, TEXT).await?;
    let count = match proxy.get_property::<i32>("CharacterCount").await {
        Err(why) if unsupported(&why) || lacks_text(conn, target, &why).await => None,
        count => Some(count.map_err(|why| heard(why.into()))?),
    };
    let text = match count {
        Some(count) if count > 0 => text_between(&proxy, 0, count).await?,
        _ => get_name(conn, target).await.map_err(heard)?,
    };
    let selected = match count {
        Some(_) => selected_text(&proxy).await?,
        None => None,
    };
    Ok(ElementOutcome::ReadText { text, selected })
}

/// Whether `why` only says that the element has no text of its own. GTK 3,
/// Firefox and Electron answer with a plain failure then.
async fn lacks_text(conn: &Connection, target: &AtspiRef, why: &zbus::Error) -> bool {
    if call_timed_out(why) {
        return false;
    }
    let Ok(proxy) = node_proxy(conn, target, "org.a11y.atspi.Accessible").await else {
        return false;
    };
    let has: zbus::Result<Vec<String>> = proxy.call("GetInterfaces", &()).await;
    has.is_ok_and(|has| !has.iter().any(|name| name == TEXT))
}

async fn text_between(proxy: &zbus::Proxy<'_>, start: i32, end: i32) -> Result<String> {
    let text = proxy.call("GetText", &(start, end)).await;
    text.map_err(|why: zbus::Error| heard(why.into()))
}

async fn selected_text(proxy: &zbus::Proxy<'_>) -> Result<Option<String>> {
    let count: Option<i32> = said(proxy.call("GetNSelections", &()).await)?;
    if count.unwrap_or(0) <= 0 {
        return Ok(None);
    }
    let selection: Option<(i32, i32)> = match proxy.call("GetSelection", &(0_i32,)).await {
        // The selection went away since.
        Err(why) if is_error(&why, "InvalidArgs") => None,
        selection => said(selection)?,
    };
    match selection {
        Some((start, end)) if end > start => Ok(Some(text_between(proxy, start, end).await?)),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::required;

    #[test]
    fn an_edit_without_a_value_is_refused_and_an_empty_one_clears() {
        let refused = required("set_value", None).unwrap_err().to_string();
        assert_eq!(refused, "value is required for set_value");
        assert_eq!(required("set_value", Some("")).unwrap(), "");
    }
}
