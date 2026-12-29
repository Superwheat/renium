//! The gamepad, keys and mouse buttons of a Play client in a Studio with a
//! window, through the VirtualInputManager of its place.
use super::super::super::functions::Played;
use super::*;

pub(in super::super) struct InputManager {
    native: NativeProperty,
    functions: HashMap<&'static str, (Arc<Member>, Bound)>,
}

impl InputManager {
    /// The one in which the plugin put an instance named `mark`, of a place
    /// called `title`.
    pub(in super::super) fn of(pid: u32, title: &str, mark: &str) -> Result<Self> {
        let timeout = Duration::from_secs(5);
        let path = ["VirtualInputManager", mark].map(str::to_string);
        let mut memory = Memory::for_process(pid, timeout)?;
        let place = place_that_holds(&mut memory, title, &path)?;
        let (path, name) = (&path[..1], "Name");
        let mut native =
            discover_property(pid, title, path, &[], name, timeout, None, Some(place))?;
        let identity = native.invoke(0)?;
        native.parameters[664..680].copy_from_slice(&identity[..16]);
        let functions = HashMap::new();
        Ok(Self { native, functions })
    }

    pub(in super::super) fn play(
        &mut self,
        (name, input): Played,
        timeout: Duration,
    ) -> Result<()> {
        let native = &mut self.native;
        native.memory.deadline = Instant::now() + timeout;
        let (member, call) = match self.functions.entry(name) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => {
                let member = native.function(name)?;
                let call = native.memory.build.call(name, &member)?;
                new.insert((member, call))
            }
        };
        native.put_call(input, member, *call)?;
        native.call_function_answer(timeout).map(drop)
    }
}
