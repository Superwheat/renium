//! Terrain's voxels, read and written whole through its two grid properties.
use super::*;

pub(crate) struct NativeTerrain {
    fingerprint: [u8; 64],
    property: NativeProperty,
    bindings: Vec<u8>,
}

impl NativeTerrain {
    pub(crate) fn instance_id(&self) -> &str {
        &self.property.instance_id
    }
}

pub(crate) fn prepare_terrain(
    pid: u32,
    title: &str,
    path: &[String],
    ordinals: &[usize],
    timeout: Duration,
) -> Result<NativeTerrain> {
    super::super::super::probes::run(pid, title, NativeOperation::Terrain)?;
    let mut property = prepare_property(pid, title, path, ordinals, "Name", timeout)?;
    property.property = "SmoothGrid".into();
    anyhow::ensure!(
        property.class_name == "Terrain",
        "Native voxel target is not Terrain"
    );
    let instance = read_u64(&property.parameters, 8).unwrap();
    let mut output = binding(&property.memory, instance)?;
    let acquisition = prepare_property(pid, title, path, ordinals, "AcquisitionMethod", timeout)?;
    acquisition.ensure_writable()?;
    for offset in [24, 32, 48, 56, 104, 112] {
        output.extend_from_slice(&acquisition.parameters[offset..offset + 8]);
    }
    Ok(NativeTerrain {
        fingerprint: [0; 64],
        property,
        bindings: output,
    })
}

fn binding(memory: &Memory, instance: u64) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(16);
    for name in ["SmoothGrid", "PhysicsGrid"] {
        let member = memory.reflected(memory.member(instance, name)?)?;
        let grid = memory.build.grid(&member)?;
        let functions = memory.verified(&[grid.get.function, grid.set.function])?;
        output.extend([memory.loaded(grid.binding), memory.loaded(grid.table)]);
        output.extend(functions);
        output.extend([grid.get.slot, grid.set.slot]);
    }
    let member = memory.reflected(memory.member(instance, "Clear")?)?;
    let clear = memory.build.call("Clear", &member)?;
    output.extend([
        memory.loaded(member.descriptor),
        memory.table(&member)?,
        clear.field,
        memory.verified(&[clear.function])?[0],
    ]);
    Ok(output.into_iter().flat_map(u64::to_le_bytes).collect())
}

impl NativeTerrain {
    pub(crate) fn fingerprint(&self) -> String {
        base64::encode(self.fingerprint)
    }
    pub(crate) fn expect(&mut self, encoded: &str) -> Result<()> {
        self.fingerprint = base64::decode(encoded)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("Invalid Terrain baseline"))?;
        Ok(())
    }
    pub(crate) fn write(
        &mut self,
        token: &str,
        smooth: Option<&[u8]>,
        physics: Option<&[u8]>,
    ) -> Result<bool> {
        self.write_with_flags(token, smooth, physics, 0)
    }
    pub(crate) fn lock_baseline(&mut self, token: &str) -> Result<()> {
        let _ = self.write_with_flags(token, None, None, 8)?;
        Ok(())
    }
    pub(crate) fn write_after_clear(
        &mut self,
        token: &str,
        smooth: Option<&[u8]>,
        physics: Option<&[u8]>,
    ) -> Result<bool> {
        self.write_with_flags(token, smooth, physics, 16)
    }
    fn write_with_flags(
        &mut self,
        token: &str,
        smooth: Option<&[u8]>,
        physics: Option<&[u8]>,
        extra_flags: u32,
    ) -> Result<bool> {
        let payload = crate::studio::native::serializer::terrain_payload(
            &self.bindings,
            token,
            &self.fingerprint,
            smooth,
            physics,
            extra_flags,
        )?;
        self.property.parameters.truncate(66216);
        self.property.parameters.extend_from_slice(&payload);
        let output = self.property.invoke(7)?;
        anyhow::ensure!(output.len() == 81, "Incomplete Terrain write response");
        self.fingerprint.copy_from_slice(&output[17..81]);
        Ok(output[16] != 0)
    }
}
