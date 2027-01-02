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
        answered(&serializer::studio_post(
            self.scope.pid,
            &title,
            (url, content_type),
            body,
            &self.declared,
        )?)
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

/// The text of a yielding call's answer, or what Roblox refused it with.
fn answered(answer: &Value) -> Result<String> {
    let text = answer["text"].as_str().unwrap_or_default();
    anyhow::ensure!(answer["httpError"] != true, "Roblox answered {text}");
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::bridge::routing_tests::{edit_info, fixture};
    use play_state_tests::answering;

    #[test]
    fn a_login_is_used_only_while_its_studio_is_connected() {
        let bridge = fixture();
        assert!(StudioLogin::connect(&bridge).is_err());
        let engine = |_: &str, _: &Value| json!({ "ok": true, "results": [{ "Enum": [1] }] });
        let first = answering(std::process::id(), &bridge, edit_info("first", 20), engine);
        let login = StudioLogin::connect(&bridge).unwrap();
        assert_eq!(login.declared, json!({ "Enum": [1] }));
        first.shutdown(std::net::Shutdown::Both).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !bridge.list_bridge_clients().is_empty() {
            assert!(Instant::now() < deadline, "the closed Studio stays listed");
            thread::yield_now();
        }
        let _second = answering(std::process::id(), &bridge, edit_info("second", 20), engine);
        for refused in [
            login.get("https://apis.roblox.com/a").unwrap_err(),
            login
                .post("https://apis.roblox.com/a", "application/json", b"{}")
                .unwrap_err(),
        ] {
            assert!(
                format!("{refused:#}").contains("No connected Studio bridge found"),
                "{refused:#}"
            );
        }
    }

    #[test]
    fn what_roblox_refuses_is_an_error_with_its_answer() {
        assert_eq!(answered(&json!({ "text": "{}" })).unwrap(), "{}");
        let refused = answered(&json!({ "text": "403 no", "httpError": true }));
        assert_eq!(refused.unwrap_err().to_string(), "Roblox answered 403 no");
    }
}
