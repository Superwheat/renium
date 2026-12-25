//! Discover BinaryString access through the descriptor's native copy method.
use super::*;

pub(crate) struct NativeTerrain {
    fingerprint: [u8; 64],
    property: NativeProperty,
    bindings: Vec<u8>,
}

pub(super) fn from_prepared(
    property: NativeProperty,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    title: &str,
) -> Result<NativeTerrain> {
    anyhow::ensure!(
        property.class_name == "Terrain",
        "Native voxel target is not Terrain"
    );
    property.memory.authorize(NativeOperation::Terrain, title)?;
    let instance = read_u64(&property.parameters, 16)? as usize;
    let output = terrain_bindings(&property.memory, studio, layout, model, instance)?;
    Ok(NativeTerrain {
        fingerprint: [0; 64],
        property,
        bindings: output,
    })
}

pub(crate) fn prepare_terrain(
    pid: u32,
    title: &str,
    path: &[String],
    ordinals: &[usize],
    timeout: Duration,
) -> Result<NativeTerrain> {
    let mut batch = NativePropertyBatch::new(
        pid,
        title,
        &[NativePropertyPath {
            segments: path,
            ordinals,
        }],
        timeout,
    )?;
    batch.prepare_terrain(0, title, timeout)
}

fn terrain_bindings(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    instance: usize,
) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(96);
    for name in ["SmoothGrid", "PhysicsGrid"] {
        let descriptor = find_class_member_descriptor(memory, instance, model.layout, name)?;
        anyhow::ensure!(
            read_rtti_type(memory, descriptor, studio.base, studio.size).as_deref()
                == Some(
                    ".?AV?$PropDescriptor@VMegaClusterInstance@RBX@@VBinaryString@2@@Reflection@RBX@@"
                ),
            "Unsupported Terrain property type"
        );
        let table = table_rva(memory, studio, descriptor)?;
        let (field, get_slot, set_slot) =
            read_image(&studio.path, |image| accessors::property_copy(image, table))?;
        let binding = memory.read_u64(descriptor + field)? as usize;
        anyhow::ensure!(
            complete_reflection_type(memory, studio, binding).as_deref()
                == Some(
                    ".?AV?$GetSetImpl@P8TerrainProp@RBX@@EBA?AVBinaryString@2@XZP812@EAAXV32@@Z@?$PropDescriptor@VMegaClusterInstance@RBX@@VBinaryString@2@@Reflection@RBX@@"
                ),
            "Unsupported Terrain property accessor"
        );
        let table = memory.read_u64(binding)? as usize;
        let get = memory.read_u64(table + get_slot)? as usize;
        let set = memory.read_u64(table + set_slot)? as usize;
        verified_code(memory, studio, layout, get, 128)?;
        verified_code(memory, studio, layout, set, 256)?;
        for value in [binding, table, get, set, get_slot, set_slot] {
            output.extend_from_slice(&(value as u64).to_le_bytes());
        }
    }
    let clear = find_class_member_descriptor(memory, instance, model.layout, "Clear")?;
    anyhow::ensure!(
        read_rtti_type(memory, clear, studio.base, studio.size)
            .as_deref()
            .is_some_and(|kind| kind
                .starts_with(".?AV?$BoundFuncDesc@VMegaClusterInstance@RBX@@$$A6AXXZ$0A@")),
        "Unsupported Terrain Clear ABI"
    );
    let clear_table = memory.read_u64(clear)? as usize;
    let (slot, target) = read_image(&studio.path, |image| {
        accessors::plain_invoker(image, clear_table - studio.base)
    })?;
    verify_functions(memory, studio, &[target])?;
    // Without its own window, Studio's table leads there through the engine's code.
    let invoker = memory.read_u64(clear_table + slot)?;
    // Low bit selects the engine dispatcher ABI; aligned legacy member offsets
    // remain available on macOS, which uses a different member-pointer ABI.
    let offset = slot | 1;
    for value in [clear as u64, clear_table as u64, offset as u64, invoker] {
        output.extend_from_slice(&value.to_le_bytes());
    }
    let descriptor =
        find_class_member_descriptor(memory, instance, model.layout, "AcquisitionMethod")?;
    let (get, set) = reflection_functions(memory, studio, layout, descriptor)?;
    anyhow::ensure!(
        set != 0,
        "Terrain acquisition metadata setter is unavailable"
    );
    let table = memory.read_u64(descriptor)? as usize;
    let metadata_methods = vtable_methods(memory, studio, layout, table)?;
    let slot = |function| -> Result<usize> {
        let mut matches = Vec::new();
        for (index, method) in metadata_methods.iter().enumerate() {
            if *method == function {
                matches.push(index * 8);
            }
        }
        anyhow::ensure!(matches.len() == 1, "Ambiguous Terrain metadata binding");
        Ok(matches[0])
    };
    for value in [descriptor, table, get, set, slot(get)?, slot(set)?] {
        output.extend_from_slice(&(value as u64).to_le_bytes());
    }
    Ok(output)
}

pub(in super::super) fn probe(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<serde_json::Value> {
    let path = resolve_path(memory, model, &["Workspace".into(), "Terrain".into()], &[])?;
    let instance = path.last().context("Terrain is missing")?.instance;
    let bindings = terrain_bindings(memory, studio, layout, model, instance)?;
    Ok(
        serde_json::json!({"instance": instance, "bindings": bindings.chunks_exact(8)
        .map(|word| u64::from_le_bytes(word.try_into().unwrap())).collect::<Vec<_>>()}),
    )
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
        self.property.parameters.truncate(SIZE);
        self.property.parameters.extend_from_slice(&payload);
        self.property.invoke(7)?;
        self.fingerprint
            .copy_from_slice(&self.property.parameters[97..161]);
        Ok(self.property.parameters[96] != 0)
    }
}
