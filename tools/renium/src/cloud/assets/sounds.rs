//! What a sound is like to a player: its length, how loud it gets and how long
//! it is silent first. The store gives only a length in whole seconds, so the
//! open Studio loads the sounds and reads their waveforms.
use anyhow::Result;
use serde_json::{Value, json};

/// Loads all of `ids` at once and gives each `{ seconds, peak, heardAfter }`,
/// or false for one that did not load.
const MEASURE: &str = r"
local holder = Instance.new('Folder')
holder.Archivable = false
holder.Parent = game:GetService('CoreGui')
local out, left, deadline = table.create(#ids, false), #ids, os.clock() + 5
for index, id in ids do
	task.spawn(function()
		pcall(function()
			local player = Instance.new('AudioPlayer')
			player.Asset = 'rbxassetid://' .. id
			player.Parent = holder
			while not player.IsReady and os.clock() < deadline do task.wait() end
			if not player.IsReady then return end
			local seconds = player.TimeLength
			local found = { seconds = seconds }
			out[index] = found
			local wave = player:GetWaveformAsync(NumberRange.new(0, seconds), math.clamp(math.round(seconds * 4000), 400, 20000))
			local peak = 0
			for _, value in wave do peak = math.max(peak, math.abs(value)) end
			for at, value in wave do
				if peak > 0 and math.abs(value) >= peak / 10 then
					found.peak, found.heardAfter = peak, (at - 1) / #wave * seconds
					break
				end
			end
		end)
		left -= 1
	end)
end
while left > 0 and os.clock() < deadline + 1 do task.wait() end
holder:Destroy()
return out";

/// Adds to each of `records`, which name sounds by `id`, what the open Studio
/// measures. False when no Studio is open.
pub(crate) fn measure(records: &mut [&mut Value]) -> Result<bool> {
    let ids = records.iter().map(|record| record["id"].to_string());
    let code = format!(
        "local ids = {{ {} }}{MEASURE}",
        ids.collect::<Vec<_>>().join(", ")
    );
    let Some(answer) = crate::bytecode::missing::edit_answer(None, || Ok(code), false)? else {
        return Ok(false);
    };
    let found = answer.as_array().into_iter().flatten();
    for (record, found) in records.iter_mut().zip(found) {
        let rounded = |key: &str, scale: f64| {
            let value = found[key].as_f64()?;
            Some((value * scale).round())
        };
        match rounded("seconds", 100.) {
            Some(hundredths) => record["seconds"] = json!(hundredths / 100.),
            None => record["loads"] = json!(false),
        }
        if let Some(peak) = rounded("peak", 100.) {
            record["peak"] = json!(peak / 100.);
        }
        if let Some(silent) = rounded("heardAfter", 1000.) {
            record["heardAfterMs"] = json!(silent);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_get_what_studio_measured() {
        crate::daemon::TEST_DAEMON.set(Some(|_, parameters| {
            let code = parameters["code"].as_str().unwrap();
            assert!(code.starts_with("local ids = { 11, 12, 13 }\n"));
            crate::studio::automation::validate_luau_syntax(code).unwrap();
            json!({ "results": [[
                { "seconds": 0.2349, "peak": 0.5, "heardAfter": 0.0123 },
                { "seconds": 3, "peak": 0 },
                false,
            ]] })
        }));
        let mut records = [11, 12, 13].map(|id| json!({ "id": id }));
        let measured = measure(&mut records.iter_mut().collect::<Vec<_>>());
        crate::daemon::TEST_DAEMON.set(None);
        assert!(measured.unwrap());
        assert_eq!(
            records,
            [
                json!({ "id": 11, "seconds": 0.23, "peak": 0.5, "heardAfterMs": 12.0 }),
                json!({ "id": 12, "seconds": 3.0, "peak": 0.0 }),
                json!({ "id": 13, "loads": false }),
            ]
        );
    }
}
