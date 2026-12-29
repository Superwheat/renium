//! Requests to Roblox under the login of a connected Studio, for the commands
//! that work without an API key.
use super::*;
use crate::automation::property_access::Scope;

/// The Studio Edit window whose login a request goes under.
pub(crate) struct StudioLogin<'a> {
    bridge: &'a BridgeServer,
    scope: Scope,
    declared: Value,
}

impl<'a> StudioLogin<'a> {
    /// The Edit window `bridge` is connected to, with the HTTP enum items its
    /// engine declares.
    pub(crate) fn connect(bridge: &'a BridgeServer) -> Result<Self> {
        let pin = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None)?;
        let scope = Scope {
            project: String::new(),
            pid: bridge.studio_pid_for_runtime(BridgeTarget::Edit, &pin.runtime_id)?,
            runtime: pin.runtime_id,
        };
        let declared = property_access::http_enum_items(bridge, &scope)?;
        Ok(Self {
            bridge,
            scope,
            declared,
        })
    }

    /// Posts `body` to a Roblox address and returns the answer's text; an
    /// HTTP error is an error that carries what Roblox answered.
    pub(crate) fn post(&self, url: &str, content_type: &str, body: &[u8]) -> Result<String> {
        use crate::studio::native::serializer;
        let title = self.window_title().map_err(serializer::not_sent)?;
        let answer = serializer::studio_post(
            self.scope.pid,
            &title,
            (url, content_type),
            body,
            &self.declared,
        )?;
        let engine = crate::studio::headless::of(self.scope.pid);
        let is_windowless = engine.is_some_and(|engine| engine.is_windowless());
        answered(&answer).map_err(|error| told_of_window(error, is_windowless))
    }

    /// Gets a Roblox address and returns the answer's text.
    pub(crate) fn get(&self, url: &str) -> Result<String> {
        use crate::studio::native::serializer;
        let title = self.window_title()?;
        let (class, function) = ("HttpRbxApiService", "GetAsyncFullUrl");
        let arguments = [json!(url)];
        serializer::validate_function_arguments(class, function, &arguments, &self.declared)?;
        let mut native = serializer::prepare_property(
            self.scope.pid,
            &title,
            &[class.to_string()],
            &[],
            "Name",
            Duration::from_secs(3),
        )?;
        native.prepare_function(self.scope.pid, &title, function, &arguments)?;
        answered(&native.call_function_answer(Duration::from_secs(30))?)
    }

    /// The title of the window the requests go through, while the Studio
    /// this login was read from is still the one connected.
    fn window_title(&self) -> Result<String> {
        let info = self
            .bridge
            .cached_bridge_info_for_target(BridgeTarget::Edit)?;
        let pid = self
            .bridge
            .studio_pid_for_runtime(BridgeTarget::Edit, &self.scope.runtime)?;
        anyhow::ensure!(
            info.runtime_id == self.scope.runtime
                && pid == self.scope.pid
                && self.declared.is_object(),
            "The Studio the request was prepared for is no longer connected"
        );
        crate::studio::native::serializer::target_name(self.scope.pid, &info.place_name)
    }
}

/// An engine without a window may refuse to post to any address. The post has
/// then not left the computer.
fn told_of_window(error: anyhow::Error, is_windowless: bool) -> anyhow::Error {
    if !is_windowless || !error.to_string().ends_with("HttpError: InvalidUrl") {
        return error;
    }
    anyhow::anyhow!(
        "Studio without a window could not send this under its login, and nothing reached Roblox. Close it with `rbx sx --save`, open the place in a window with `rbx ro --headless=false` and run this again. `rbx iu` with an Open Cloud key needs no Studio (`rbx docs opencloud`)"
    )
}

/// The text of a yielding call's answer, or what Roblox refused it with.
fn answered(answer: &Value) -> Result<String> {
    let text = answer["text"].as_str().unwrap_or_default();
    anyhow::ensure!(answer["httpError"] != true, "Roblox answered {text}");
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_post_that_an_engine_without_a_window_refuses_names_the_way_out() {
        let told = |text: &str, is_windowless| {
            let error = answered(&json!({ "text": text, "httpError": true })).unwrap_err();
            told_of_window(error, is_windowless).to_string()
        };
        let refused = "HttpError: InvalidUrl";
        assert!(told(refused, true).contains("`rbx ro --headless=false`"));
        assert_eq!(told(refused, false), format!("Roblox answered {refused}"));
        let moderated = "HTTP 403 (User is moderated)";
        assert_eq!(
            told(moderated, true),
            format!("Roblox answered {moderated}")
        );
    }
}
