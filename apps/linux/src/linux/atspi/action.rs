use super::{
    AtspiRef, Connection, Context, ElementOutcome, Face, Result, StaleElement, SwayWindow, belongs,
    connect_atspi, find_window_accessible, get_bounds, get_name, get_role, is_password_role,
    map_atspi_role, node_proxy,
};
use crate::linux::elements::Outgoing;
use std::pin::Pin;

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
            .map_err(|_| StaleElement)?;
        let name = get_name(&self.conn, &self.target)
            .await
            .map_err(|_| StaleElement)?;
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

    pub(crate) async fn perform(
        &self,
        action: &str,
        value: Option<&str>,
        go: &Go<'_>,
    ) -> Result<ElementOutcome> {
        match action {
            "read_text" => {
                go(self.face().await?).await?;
                return read_element_text(&self.conn, &self.target).await;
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
        let n: i32 = proxy.get_property("NActions").await.unwrap_or(0);
        if n <= 0 {
            return Ok(false);
        }
        let out = go(self.face().await?).await?;
        match proxy.call::<_, _, bool>("DoAction", &(0_i32,)).await {
            Ok(true) => Ok(true),
            Ok(false) => {
                if let Some(out) = out {
                    out.withdraw();
                }
                Ok(false)
            }
            // It may have run, so `out` counts it.
            Err(_) => Ok(false),
        }
    }

    async fn grab_focus(&self, go: &Go<'_>) -> Result<()> {
        let proxy = self.proxy("org.a11y.atspi.Component").await?;
        let _out = go(self.face().await?).await?;
        let focused: bool = proxy.call("GrabFocus", &()).await?;
        if !focused {
            anyhow::bail!("AT-SPI Component.GrabFocus returned false");
        }
        Ok(())
    }

    async fn set_text(&self, text: &str, go: &Go<'_>) -> Result<()> {
        let proxy = self.proxy("org.a11y.atspi.EditableText").await?;
        let _out = go(self.face().await?).await?;
        let ok: bool = proxy.call("SetTextContents", &(text,)).await?;
        if !ok {
            anyhow::bail!("AT-SPI EditableText.SetTextContents returned false");
        }
        Ok(())
    }

    async fn insert_text(&self, text: &str, go: &Go<'_>) -> Result<()> {
        let text_proxy = self.proxy("org.a11y.atspi.Text").await?;
        let caret: i32 = text_proxy.get_property("CaretOffset").await.unwrap_or(0);
        let edit_proxy = self.proxy("org.a11y.atspi.EditableText").await?;
        let len = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
        let _out = go(self.face().await?).await?;
        let ok: bool = edit_proxy.call("InsertText", &(caret, text, len)).await?;
        if !ok {
            anyhow::bail!("AT-SPI EditableText.InsertText returned false");
        }
        Ok(())
    }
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
