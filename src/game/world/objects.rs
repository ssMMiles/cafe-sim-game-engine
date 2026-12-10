//! Placed level entities and their per-chunk persistence.
//!
//! Entities are stored per-chunk alongside terrain data:
//! `worlds/{id}/chunks/chunk_X_Y.objects`
//!
//! A placed entity is a mesh instance, a light, or a bare transform anchor
//! (see [`PlacedKind`]), optionally carrying a list of [`ScriptBinding`]s
//! that associate it with scripts exported by dynamic plugins. Script bindings
//! are parsed, held on the entity, and re-serialized verbatim; the host does
//! not act on them yet (that is the hydration work in a later phase), so a
//! load → save round trip never loses authored bindings.
//!
//! # Format history
//! - v2: `objects: Vec<PlacedObjectRecord>`, mesh instances only.
//! - v3: `entities: Vec<PlacedEntityRecord>` with a `kind` and `scripts`.
//! - v4: light `intensity` in lightmap units (same layout as v3).
//! - v5: `parent: Option<u64>` for editor grouping, and `PlacedKind::Group`.
//! - v6: `prefab: Option<PrefabInstanceData>` on the root of a prefab
//!   instance (members are expanded from the library, never stored).
//!
//! Older files are still read (see [`legacy`]) and upgraded in memory; they
//! are rewritten as the current version the next time the chunk is saved.

use avian3d::prelude::*;
use bevy::prelude::*;
use rkyv::{Archive, Deserialize, Serialize, rancor::Error as RkyvError};
use std::collections::{HashMap, HashSet};
#[cfg(not(all(target_arch = "wasm32", feature = "opfs")))]
use std::fs;

use engine_api::{AutoCollider, ScriptBinding, ScriptBindings};

use crate::game::{
    GameEntity,
    gltf_loading::{ConvertToToon, Interactable},
    world::terrain::storage::StorageError,
};

use crate::game::world::prefabs::{PrefabInstanceData, PrefabLibrary, expand_records};
use crate::game::world::terrain::storage::TerrainWorld;
use crate::game::world::terrain::{CHUNK_SIZE, TILE_SIZE};

// File format constants
const CHUNK_OBJECTS_MAGIC: &[u8; 4] = b"COBJ";
/// Version 3: records generalised from mesh-only `PlacedObjectRecord` to
/// `PlacedEntityRecord` (kind + scripts). Version 4: light `intensity`
/// reinterpreted from bevy photometric units into lightmap units for the
/// baked lighting pipeline. Version 5: `parent` (editor grouping) and the
/// `Group` kind. Version 6: `prefab` on instance roots. Version 7: lights
/// gained `falloff` — a field *inside* a `PlacedKind` variant, which changes
/// the archived enum, so every older reader goes through
/// [`legacy::PlacedKindV6`]. Versions 2–6 are still readable.
pub const CHUNK_OBJECTS_VERSION: u32 = 7;

// Chunk world size in units: (CHUNK_SIZE - 1) * TILE_SIZE.
pub const CHUNK_WORLD_SIZE: f32 = (CHUNK_SIZE - 1) as f32 * TILE_SIZE.0;

// ============================================================================
// Serializable Data Structures (v3)
// ============================================================================

/// One placed thing in a level: a mesh, a light, or a bare anchor.
#[derive(Archive, Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PlacedEntityRecord {
    /// Stable id within this world, allocated by [`PlacedObjectRegistry`].
    /// Also keys the object's baked lightmap on disk.
    pub id: u64,
    /// Editor-facing label. May be empty.
    pub name: String,
    pub position: [f32; 3],
    /// Quaternion, xyzw.
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub kind: PlacedKind,
    pub scripts: Vec<ScriptBinding>,
    /// Id of the [`PlacedKind::Group`] this entity is filed under in the
    /// editor's outliner, if any. Purely organisational: no transform
    /// parenting, and the entity streams with its own chunk regardless of
    /// where the group lives (see `docs/archive/EDITOR_UI_DESIGN.md` §7).
    pub parent: Option<u64>,
    /// Set on the root of a prefab instance. Members are expanded from the
    /// prefab library at spawn and never written to chunk files, which is
    /// what makes a prefab edit reach every instance
    /// (`docs/archive/PREFABS_PLAN.md`).
    pub prefab: Option<PrefabInstanceData>,
}

impl PlacedEntityRecord {
    /// Build an unnamed record of `kind` at `transform` with no scripts — the
    /// shape the editor's placement click produces.
    pub fn new(id: u64, kind: PlacedKind, transform: &Transform) -> Self {
        Self {
            id,
            name: String::new(),
            position: transform.translation.into(),
            rotation: quat_to_array(transform.rotation),
            scale: transform.scale.into(),
            kind,
            scripts: Vec::new(),
            parent: None,
            prefab: None,
        }
    }

    pub fn with_scripts(mut self, scripts: Vec<ScriptBinding>) -> Self {
        self.scripts = scripts;
        self
    }

    pub fn with_parent(mut self, parent: Option<u64>) -> Self {
        self.parent = parent;
        self
    }

    pub fn transform(&self) -> Transform {
        Transform {
            translation: Vec3::from(self.position),
            rotation: quat_from_array(self.rotation),
            scale: Vec3::from(self.scale),
        }
    }
}

/// What a placed entity actually is. New variants must be appended, never
/// reordered — rkyv encodes enum variants positionally.
#[derive(Archive, Deserialize, Serialize, Clone, Debug, PartialEq)]
pub enum PlacedKind {
    Mesh {
        asset_path: String,
        collider: ColliderMode,
    },
    /// A baked point light. Never spawned as a bevy `PointLight` — see
    /// `spawn_placed_entity`.
    PointLight {
        /// Linear RGB.
        color: [f32; 3],
        /// Radiance at the light, in lightmap units (1.0 ≈ full base colour
        /// on a surface facing it from close up). Not lumens.
        intensity: f32,
        /// World units at which the light falls off to nothing. The falloff
        /// is smooth and bounded, not physical inverse-square.
        range: f32,
        /// Shape of the falloff within `range`: attenuation is
        /// `(1 − (d/r)²)^falloff`. 2 is the historical curve; lower spreads
        /// the light out towards its range, higher pulls it in around the
        /// lamp. See [`PlacedKind::DEFAULT_FALLOFF`].
        falloff: f32,
        /// Unused: baked lights always cast baked shadows. Retained so the
        /// record shape is stable for a future dynamic-light option.
        shadows: bool,
    },
    /// A baked spot light. Never spawned as a bevy `SpotLight`.
    SpotLight {
        /// Linear RGB.
        color: [f32; 3],
        /// Radiance at the light, in lightmap units. Not lumens.
        intensity: f32,
        /// World units at which the light falls off to nothing.
        range: f32,
        /// As for `PointLight`.
        falloff: f32,
        /// Half-angles in radians; the cone fades between the two.
        inner_angle: f32,
        outer_angle: f32,
        /// Unused: baked lights always cast baked shadows.
        shadows: bool,
    },
    /// Transform only — a spawn point or script anchor.
    Empty,
    /// An outliner folder. Has a transform (moving it moves its members by
    /// the same delta, as an editor operation) but no visual or physics.
    Group,
}

impl PlacedKind {
    /// The falloff exponent every light had before it became a field: the
    /// `(1 − (d/r)²)²` curve. Also what upgraded records get, so an old
    /// world bakes identically.
    pub const DEFAULT_FALLOFF: f32 = 2.0;

    pub fn mesh(asset_path: impl Into<String>) -> Self {
        PlacedKind::Mesh {
            asset_path: asset_path.into(),
            collider: ColliderMode::Trimesh,
        }
    }

    /// A warm interior light with the same reach cafe-sim's hand-placed
    /// lights used — a sensible starting point for an editor-placed light.
    pub fn point_light() -> Self {
        PlacedKind::PointLight {
            color: [1.0, 0.85, 0.6],
            intensity: 1.0,
            range: 14.0,
            falloff: Self::DEFAULT_FALLOFF,
            shadows: false,
        }
    }

    pub fn spot_light() -> Self {
        PlacedKind::SpotLight {
            color: [1.0, 0.95, 0.85],
            intensity: 1.5,
            range: 20.0,
            falloff: Self::DEFAULT_FALLOFF,
            inner_angle: 0.4,
            outer_angle: 0.7,
            shadows: false,
        }
    }

    pub fn is_mesh(&self) -> bool {
        matches!(self, PlacedKind::Mesh { .. })
    }

    pub fn is_light(&self) -> bool {
        matches!(
            self,
            PlacedKind::PointLight { .. } | PlacedKind::SpotLight { .. }
        )
    }

    pub fn is_group(&self) -> bool {
        matches!(self, PlacedKind::Group)
    }

    /// Short editor label for this kind.
    pub fn label(&self) -> &'static str {
        match self {
            PlacedKind::Mesh { .. } => "Mesh",
            PlacedKind::PointLight { .. } => "Point Light",
            PlacedKind::SpotLight { .. } => "Spot Light",
            PlacedKind::Empty => "Empty",
            PlacedKind::Group => "Group",
        }
    }
}

/// How a placed mesh participates in physics.
#[derive(Archive, Deserialize, Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColliderMode {
    /// Static trimesh built from the mesh hierarchy.
    #[default]
    Trimesh,
    /// No collider at all (decoration).
    None,
}

// Script bindings are defined in `engine-api` (see the `script` module there)
// so plugins and the host share one definition with a stable `TypeId` across
// the dylib boundary. The on-disk format reuses `ScriptBinding` verbatim
// rather than mirroring it, so the serialized and runtime shapes cannot drift.

#[derive(Archive, Deserialize, Serialize, Clone, Debug)]
pub struct ChunkObjectsFile {
    pub version: u32,
    pub chunk_x: i32,
    pub chunk_y: i32,
    pub entities: Vec<PlacedEntityRecord>,
}

// ============================================================================
// Legacy (v2) format
// ============================================================================

/// Older on-disk shapes, retained so existing worlds keep loading. Parsed by
/// [`parse_chunk_objects_from_bytes`] and upgraded in memory; never written.
pub mod legacy {
    use super::{ChunkObjectsFile, ColliderMode, PlacedEntityRecord, PlacedKind};
    use crate::game::world::prefabs::{PrefabInstanceData, PrefabOverride};
    use engine_api::ScriptBinding;
    use rkyv::{Archive, Deserialize, Serialize};

    /// `PlacedKind` as archived through v6: lights without `falloff`. rkyv
    /// lays a variant's fields out positionally, so adding one changed the
    /// archived shape of *every* record holding a kind — chunk objects of
    /// every version, and prefab files — and all of them read through this
    /// and [`PlacedKindV6::upgrade`].
    #[derive(Archive, Deserialize, Serialize, Clone, Debug, PartialEq)]
    pub enum PlacedKindV6 {
        Mesh {
            asset_path: String,
            collider: ColliderMode,
        },
        PointLight {
            color: [f32; 3],
            intensity: f32,
            range: f32,
            shadows: bool,
        },
        SpotLight {
            color: [f32; 3],
            intensity: f32,
            range: f32,
            inner_angle: f32,
            outer_angle: f32,
            shadows: bool,
        },
        Empty,
        Group,
    }

    impl PlacedKindV6 {
        /// Lights take the exponent they always implicitly had, so the
        /// upgraded world bakes to the same texels.
        pub fn upgrade(self) -> PlacedKind {
            match self {
                PlacedKindV6::Mesh {
                    asset_path,
                    collider,
                } => PlacedKind::Mesh {
                    asset_path,
                    collider,
                },
                PlacedKindV6::PointLight {
                    color,
                    intensity,
                    range,
                    shadows,
                } => PlacedKind::PointLight {
                    color,
                    intensity,
                    range,
                    falloff: PlacedKind::DEFAULT_FALLOFF,
                    shadows,
                },
                PlacedKindV6::SpotLight {
                    color,
                    intensity,
                    range,
                    inner_angle,
                    outer_angle,
                    shadows,
                } => PlacedKind::SpotLight {
                    color,
                    intensity,
                    range,
                    falloff: PlacedKind::DEFAULT_FALLOFF,
                    inner_angle,
                    outer_angle,
                    shadows,
                },
                PlacedKindV6::Empty => PlacedKind::Empty,
                PlacedKindV6::Group => PlacedKind::Group,
            }
        }
    }

    /// `PrefabOverride` with a v6 kind.
    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct PrefabOverrideV6 {
        pub local: u32,
        pub removed: bool,
        pub transform: Option<([f32; 3], [f32; 4], [f32; 3])>,
        pub name: Option<String>,
        pub kind: Option<PlacedKindV6>,
        pub scripts: Option<Vec<ScriptBinding>>,
    }

    impl PrefabOverrideV6 {
        pub fn upgrade(self) -> PrefabOverride {
            PrefabOverride {
                local: self.local,
                removed: self.removed,
                transform: self.transform,
                name: self.name,
                kind: self.kind.map(PlacedKindV6::upgrade),
                scripts: self.scripts,
            }
        }
    }

    /// `PrefabInstanceData` with v6 overrides.
    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct PrefabInstanceDataV6 {
        pub name: String,
        pub member_ids: Vec<(u64, u64)>,
        pub overrides: Vec<PrefabOverrideV6>,
    }

    impl PrefabInstanceDataV6 {
        pub fn upgrade(self) -> PrefabInstanceData {
            PrefabInstanceData {
                name: self.name,
                member_ids: self.member_ids,
                overrides: self
                    .overrides
                    .into_iter()
                    .map(PrefabOverrideV6::upgrade)
                    .collect(),
            }
        }
    }

    /// v6 record: the current shape with a v6 kind. Also what a v1 prefab
    /// file holds.
    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct PlacedEntityRecordV6 {
        pub id: u64,
        pub name: String,
        pub position: [f32; 3],
        pub rotation: [f32; 4],
        pub scale: [f32; 3],
        pub kind: PlacedKindV6,
        pub scripts: Vec<ScriptBinding>,
        pub parent: Option<u64>,
        pub prefab: Option<PrefabInstanceDataV6>,
    }

    impl PlacedEntityRecordV6 {
        pub fn upgrade(self) -> PlacedEntityRecord {
            PlacedEntityRecord {
                id: self.id,
                name: self.name,
                position: self.position,
                rotation: self.rotation,
                scale: self.scale,
                kind: self.kind.upgrade(),
                scripts: self.scripts,
                parent: self.parent,
                prefab: self.prefab.map(PrefabInstanceDataV6::upgrade),
            }
        }
    }

    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct ChunkObjectsFileV6 {
        pub version: u32,
        pub chunk_x: i32,
        pub chunk_y: i32,
        pub entities: Vec<PlacedEntityRecordV6>,
    }

    /// v6 → v7: only the kind changed.
    pub fn upgrade_v6(old: ChunkObjectsFileV6) -> ChunkObjectsFile {
        ChunkObjectsFile {
            version: super::CHUNK_OBJECTS_VERSION,
            chunk_x: old.chunk_x,
            chunk_y: old.chunk_y,
            entities: old
                .entities
                .into_iter()
                .map(PlacedEntityRecordV6::upgrade)
                .collect(),
        }
    }

    /// v5 record: no `prefab`.
    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct PlacedEntityRecordV5 {
        pub id: u64,
        pub name: String,
        pub position: [f32; 3],
        pub rotation: [f32; 4],
        pub scale: [f32; 3],
        pub kind: PlacedKindV6,
        pub scripts: Vec<ScriptBinding>,
        pub parent: Option<u64>,
    }

    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct ChunkObjectsFileV5 {
        pub version: u32,
        pub chunk_x: i32,
        pub chunk_y: i32,
        pub entities: Vec<PlacedEntityRecordV5>,
    }

    /// v5 → v6: nothing was a prefab instance yet.
    pub fn upgrade_v5(old: ChunkObjectsFileV5) -> ChunkObjectsFile {
        ChunkObjectsFile {
            version: super::CHUNK_OBJECTS_VERSION,
            chunk_x: old.chunk_x,
            chunk_y: old.chunk_y,
            entities: old
                .entities
                .into_iter()
                .map(|e| PlacedEntityRecord {
                    id: e.id,
                    name: e.name,
                    position: e.position,
                    rotation: e.rotation,
                    scale: e.scale,
                    kind: e.kind.upgrade(),
                    scripts: e.scripts,
                    parent: e.parent,
                    prefab: None,
                })
                .collect(),
        }
    }

    /// v3/v4 record: no `parent`. (`PlacedKind` gained `Group` in v5, but as
    /// an appended variant it reads old files unchanged.)
    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct PlacedEntityRecordV4 {
        pub id: u64,
        pub name: String,
        pub position: [f32; 3],
        pub rotation: [f32; 4],
        pub scale: [f32; 3],
        pub kind: PlacedKindV6,
        pub scripts: Vec<ScriptBinding>,
    }

    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct ChunkObjectsFileV4 {
        pub version: u32,
        pub chunk_x: i32,
        pub chunk_y: i32,
        pub entities: Vec<PlacedEntityRecordV4>,
    }

    /// v4 → v5: nothing was grouped yet.
    pub fn upgrade_v4(old: ChunkObjectsFileV4) -> ChunkObjectsFile {
        ChunkObjectsFile {
            version: super::CHUNK_OBJECTS_VERSION,
            chunk_x: old.chunk_x,
            chunk_y: old.chunk_y,
            entities: old
                .entities
                .into_iter()
                .map(|e| PlacedEntityRecord {
                    id: e.id,
                    name: e.name,
                    position: e.position,
                    rotation: e.rotation,
                    scale: e.scale,
                    kind: e.kind.upgrade(),
                    scripts: e.scripts,
                    parent: None,
                    prefab: None,
                })
                .collect(),
        }
    }

    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct PlacedObjectRecordV2 {
        pub id: u64,
        pub asset_path: String,
        pub position: [f32; 3],
        pub rotation: [f32; 4],
        pub scale: [f32; 3],
    }

    #[derive(Archive, Deserialize, Serialize, Clone, Debug)]
    pub struct ChunkObjectsFileV2 {
        pub version: u32,
        pub chunk_x: i32,
        pub chunk_y: i32,
        pub objects: Vec<PlacedObjectRecordV2>,
    }

    /// v3 → v4: light `intensity` was in bevy photometric units (lumens for
    /// point lights, ~100 000 for a room light); v4 reads it as lightmap
    /// units, where 1.0 is roughly "full base colour up close". There is no
    /// meaningful conversion between the two — the old numbers would read as
    /// blinding white — so lights adopt the current preset intensity and can
    /// be re-tuned by hand.
    pub fn rescale_v3_light_intensities(file: &mut ChunkObjectsFile) {
        for entity in &mut file.entities {
            match &mut entity.kind {
                PlacedKind::PointLight { intensity, .. } => {
                    *intensity = match PlacedKind::point_light() {
                        PlacedKind::PointLight { intensity, .. } => intensity,
                        _ => unreachable!(),
                    };
                }
                PlacedKind::SpotLight { intensity, .. } => {
                    *intensity = match PlacedKind::spot_light() {
                        PlacedKind::SpotLight { intensity, .. } => intensity,
                        _ => unreachable!(),
                    };
                }
                _ => {}
            }
        }
    }

    /// Every v2 record was a trimesh-collided mesh with no scripts.
    pub fn upgrade(old: ChunkObjectsFileV2) -> ChunkObjectsFile {
        ChunkObjectsFile {
            version: super::CHUNK_OBJECTS_VERSION,
            chunk_x: old.chunk_x,
            chunk_y: old.chunk_y,
            entities: old
                .objects
                .into_iter()
                .map(|o| PlacedEntityRecord {
                    id: o.id,
                    name: String::new(),
                    position: o.position,
                    rotation: o.rotation,
                    scale: o.scale,
                    kind: PlacedKind::Mesh {
                        asset_path: o.asset_path,
                        collider: ColliderMode::Trimesh,
                    },
                    scripts: Vec::new(),
                    parent: None,
                    prefab: None,
                })
                .collect(),
        }
    }
}

// ============================================================================
// Runtime Types
// ============================================================================

/// Attached to each placed entity. Holds everything needed to re-serialize the
/// entity without consulting the file it came from, so edits to one field
/// never drop the others.
#[derive(Component, Clone, Debug)]
pub struct PlacedObject {
    pub id: u64,
    pub chunk: (i32, i32),
    pub name: String,
    pub kind: PlacedKind,
    /// Outliner group this entity is filed under (a `PlacedKind::Group`'s
    /// id). Organisational only — see [`PlacedEntityRecord::parent`].
    pub parent: Option<u64>,
    /// Mirrors [`PlacedEntityRecord::prefab`]: present on instance roots.
    /// Members are ordinary entities whose ids appear in a root's
    /// `member_ids` — `PlacedObjectRegistry::prefab_member_ids` is the set.
    pub prefab: Option<PrefabInstanceData>,
}

impl PlacedObject {
    /// Editor-facing label: the name, or the kind when unnamed.
    pub fn display_name(&self) -> String {
        if self.name.is_empty() {
            self.kind.label().to_owned()
        } else {
            self.name.clone()
        }
    }

    /// A name for a new entity based on `base` that no live entity displays
    /// already: `base` itself if it is free, else the first free `stem N`
    /// (`rock`, `rock 1`, `rock 2`, …). The stem drops a trailing counter, so
    /// duplicating `rock 1` gives `rock 2`, not `rock 1 1`. Only loaded
    /// entities are seen — a world that hasn't streamed in can still hold one.
    pub fn unique_name<'a>(
        base: &str,
        taken: impl IntoIterator<Item = &'a PlacedObject>,
    ) -> String {
        let taken: HashSet<String> = taken.into_iter().map(Self::display_name).collect();
        if !taken.contains(base) {
            return base.to_owned();
        }
        let stem = match base.rsplit_once(' ') {
            Some((stem, n))
                if !stem.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) =>
            {
                stem
            }
            _ => base,
        };
        (1..)
            .map(|n| format!("{stem} {n}"))
            .find(|name| !taken.contains(name))
            .expect("finitely many names are taken")
    }

    /// Rebuild the on-disk record from live component state.
    ///
    /// Script bindings live in the separate [`ScriptBindings`] component (the
    /// shared `engine-api` type the hydration pass reads), so they are passed
    /// in rather than duplicated here — one source of truth means an edit to
    /// the bindings can't be silently dropped on save.
    pub fn to_record(
        &self,
        transform: &Transform,
        bindings: Option<&ScriptBindings>,
    ) -> PlacedEntityRecord {
        PlacedEntityRecord {
            id: self.id,
            name: self.name.clone(),
            position: transform.translation.into(),
            rotation: quat_to_array(transform.rotation),
            scale: transform.scale.into(),
            kind: self.kind.clone(),
            scripts: bindings.map(|b| b.0.clone()).unwrap_or_default(),
            parent: self.parent,
            prefab: self.prefab.clone(),
        }
    }
}

/// Global registry of all placed entities.
#[derive(Resource, Default)]
pub struct PlacedObjectRegistry {
    pub by_id: HashMap<u64, Entity>,
    pub next_id: u64,
    pub dirty_chunks: HashSet<(i32, i32)>,
    /// `next_id` is only trustworthy once [`seed_placed_ids`] has applied the
    /// world's saved `next_entity_id` counter. Until then `alloc_id` could
    /// hand out an id already used by an entity in a not-yet-streamed chunk —
    /// colliding baked lightmap files and breaking `PropValue::EntityRef` —
    /// so the editor refuses to place anything while this is false.
    pub ids_seeded: bool,
}

impl PlacedObjectRegistry {
    /// Schedule a chunk's `.objects` file to be rewritten on the next save.
    /// Dirty chunks are also pinned in memory by streaming until then.
    pub fn mark_dirty(&mut self, chunk: (i32, i32)) {
        self.dirty_chunks.insert(chunk);
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Advance `next_id` past `id` so future allocations can't collide with
    /// ids loaded from disk.
    pub fn observe_id(&mut self, id: u64) {
        if id >= self.next_id {
            self.next_id = id + 1;
        }
    }
}

/// Recompute an instance root record's overrides from its live members
/// (section-level diff against the definition). No-op for non-instances and
/// instances whose prefab is missing.
pub fn refresh_instance_overrides(
    record: &mut PlacedEntityRecord,
    prefabs: &PrefabLibrary,
    registry: &PlacedObjectRegistry,
    placed_query: &Query<(&PlacedObject, &Transform, Option<&ScriptBindings>)>,
) {
    let Some(inst) = record.prefab.clone() else {
        return;
    };
    let Some(def) = prefabs.get(&inst.name) else {
        return;
    };
    let member_record_of = |id: u64| {
        registry
            .by_id
            .get(&id)
            .and_then(|e| placed_query.get(*e).ok())
            .map(|(obj, transform, bindings)| obj.to_record(transform, bindings))
    };
    let overrides = crate::game::world::prefabs::compute_instance_overrides(
        def,
        &inst,
        record,
        member_record_of,
    );
    if let Some(inst) = record.prefab.as_mut() {
        inst.overrides = overrides;
    }
}

/// Ids of every loaded prefab-instance member: the entities that are
/// expanded rather than stored, so saving and snapshotting skip them.
pub fn prefab_member_ids<'a>(roots: impl Iterator<Item = &'a PlacedObject>) -> HashSet<u64> {
    roots
        .filter_map(|o| o.prefab.as_ref())
        .flat_map(|inst| inst.member_ids.iter().map(|&(_, id)| id))
        .collect()
}

/// What the editor places on the next click.
///
/// `Clone` so the grab tool can stash the current settings while it borrows
/// this resource to preview a lifted entity, and put them back afterwards.
#[derive(Resource, Clone)]
pub struct PlacementConfig {
    /// Kind (and kind-specific defaults) of the next placed entity.
    pub kind: PlacedKind,
    /// When set, the next click places an instance of this prefab instead of
    /// a bare `kind` (which mirrors the definition root's kind so previews
    /// and labels stay truthful).
    pub prefab: Option<String>,
    pub scale: Vec3,
    /// Yaw-only in practice (Alt+Scroll steps it), but stored as a full
    /// quaternion because that is what the record persists and what a grabbed
    /// entity hands back.
    pub rotation: Quat,
    /// Stamp mode: a `(plugin, script)` binding attached to every newly placed
    /// entity, seeded with the script's schema defaults. Sticky across mesh
    /// changes so a run of different meshes can share one script; cleared
    /// from the scripts panel.
    pub stamp_script: Option<(String, String)>,
}

impl Default for PlacementConfig {
    fn default() -> Self {
        Self {
            kind: PlacedKind::mesh("meshes/rock/bigrock.gltf#Scene0"),
            prefab: None,
            scale: Vec3::splat(0.75),
            rotation: Quat::IDENTITY,
            stamp_script: None,
        }
    }
}

impl PlacementConfig {
    /// Scale is meaningful only for meshes; lights and anchors ignore it, and
    /// forcing it to one keeps a stale mesh scale from leaking into a light's
    /// gizmo or a later record.
    pub fn effective_scale(&self) -> Vec3 {
        if self.kind.is_mesh() || self.prefab.is_some() {
            self.scale
        } else {
            Vec3::ONE
        }
    }
}

// ============================================================================
// Chunk Math
// ============================================================================

pub fn world_pos_to_chunk(world_x: f32, world_z: f32) -> (i32, i32) {
    let cx = (world_x / CHUNK_WORLD_SIZE).floor() as i32;
    let cy = (world_z / CHUNK_WORLD_SIZE).floor() as i32;
    (cx, cy)
}

#[inline]
pub(crate) fn quat_to_array(q: Quat) -> [f32; 4] {
    [q.x, q.y, q.z, q.w]
}

#[inline]
fn quat_from_array(q: [f32; 4]) -> Quat {
    Quat::from_xyzw(q[0], q[1], q[2], q[3])
}

// ============================================================================
// Spawn / Despawn Helpers
// ============================================================================

/// Spawn one placed entity and register it. Shared by the editor's placement
/// path and the streaming loader, so both produce identical entities.
///
/// Does **not** mark the chunk dirty — the caller decides, since streaming
/// must not dirty a chunk merely by loading it.
/// Spawn one record — expanding it first when it is a prefab-instance root.
///
/// Expansion replaces the root's kind/name/scripts with the definition's (plus
/// this instance's overrides) and spawns the members in the **root's chunk**
/// (they are saved and despawned with it). A root whose prefab is missing
/// from the library spawns bare, data intact, so it heals when the prefab
/// shows up; the status bar flags it meanwhile.
pub fn spawn_entity_record(
    commands: &mut Commands,
    asset_server: &AssetServer,
    registry: &mut PlacedObjectRegistry,
    prefabs: &PrefabLibrary,
    chunk: (i32, i32),
    record: &PlacedEntityRecord,
) -> Entity {
    if let Some(inst) = &record.prefab {
        match prefabs.get(&inst.name) {
            Some(def) => {
                let expanded = expand_records(def, record);
                let root =
                    spawn_single_record(commands, asset_server, registry, chunk, &expanded[0]);
                for member in &expanded[1..] {
                    spawn_single_record(commands, asset_server, registry, chunk, member);
                }
                return root;
            }
            None => {
                warn!(
                    "Placed id={} is an instance of missing prefab '{}'; spawned bare",
                    record.id, inst.name
                );
            }
        }
    }
    spawn_single_record(commands, asset_server, registry, chunk, record)
}

fn spawn_single_record(
    commands: &mut Commands,
    asset_server: &AssetServer,
    registry: &mut PlacedObjectRegistry,
    chunk: (i32, i32),
    record: &PlacedEntityRecord,
) -> Entity {
    let transform = record.transform();
    let placed = PlacedObject {
        id: record.id,
        chunk,
        name: record.name.clone(),
        kind: record.kind.clone(),
        parent: record.parent,
        prefab: record.prefab.clone(),
    };

    let entity = match &record.kind {
        PlacedKind::Mesh {
            asset_path,
            collider,
        } => {
            let handle: Handle<WorldAsset> = asset_server.load(asset_path);
            let entity = commands
                .spawn((
                    GameEntity,
                    placed,
                    Interactable {
                        name: if record.name.is_empty() {
                            "Object".to_string()
                        } else {
                            record.name.clone()
                        },
                        distance: 5.0,
                    },
                    ConvertToToon,
                    crate::game::world::baking::object_lightmaps::NeedsObjectLightmaps,
                    WorldAssetRoot(handle),
                    transform,
                    GlobalTransform::default(),
                    Visibility::Inherited,
                ))
                .id();
            if *collider == ColliderMode::Trimesh {
                commands.entity(entity).insert((
                    RigidBody::Static,
                    ColliderConstructorHierarchy::new(ColliderConstructor::TrimeshFromMesh),
                ));
            }
            entity
        }
        // Lights carry no bevy light component: all lighting is baked, so a
        // real `PointLight`/`SpotLight` would light nothing the toon shaders
        // draw while still costing cluster assignment and shadow-map work
        // every frame. The parameters live on `PlacedObject.kind`, which is
        // what the baker reads; `draw_light_gizmos` visualises them in the
        // editor.
        PlacedKind::PointLight { .. } | PlacedKind::SpotLight { .. } => {
            commands.spawn((GameEntity, placed, transform)).id()
        }
        PlacedKind::Empty | PlacedKind::Group => commands
            .spawn((
                GameEntity,
                placed,
                transform,
                GlobalTransform::default(),
                Visibility::Inherited,
            ))
            .id(),
    };

    // Bindings ride on their own component so the hydration pass (and, later,
    // the editor) can read and mutate them without touching `PlacedObject`.
    // `NeedsHydration` is inserted even when the naming plugin isn't loaded —
    // the marker is what lets a plugin added mid-session pick the entity up.
    if !record.scripts.is_empty() {
        commands.entity(entity).insert((
            ScriptBindings(record.scripts.clone()),
            crate::script_host::NeedsHydration,
        ));
    }

    registry.by_id.insert(record.id, entity);
    registry.observe_id(record.id);
    entity
}

#[inline]
fn linear_color(rgb: [f32; 3]) -> Color {
    Color::linear_rgb(rgb[0], rgb[1], rgb[2])
}

/// Spawn all entities described in a `ChunkObjectsFile` and register them.
pub fn spawn_chunk_objects(
    commands: &mut Commands,
    asset_server: &AssetServer,
    registry: &mut PlacedObjectRegistry,
    prefabs: &PrefabLibrary,
    chunk_objects: &ChunkObjectsFile,
) {
    let chunk = (chunk_objects.chunk_x, chunk_objects.chunk_y);
    for record in &chunk_objects.entities {
        spawn_entity_record(commands, asset_server, registry, prefabs, chunk, record);
    }
}

/// Despawn all placed entities belonging to `chunk` and remove them from the registry.
pub fn despawn_chunk_objects(
    commands: &mut Commands,
    registry: &mut PlacedObjectRegistry,
    placed_query: &Query<(Entity, &PlacedObject)>,
    chunk: (i32, i32),
) {
    let to_despawn: Vec<(u64, Entity)> = placed_query
        .iter()
        .filter(|(_, obj)| obj.chunk == chunk)
        .map(|(entity, obj)| (obj.id, entity))
        .collect();

    for (id, entity) in to_despawn {
        registry.by_id.remove(&id);
        commands.entity(entity).despawn();
    }
}

// ============================================================================
// Id Seeding
// ============================================================================

/// Seed `PlacedObjectRegistry::next_id` from the world's saved counter
/// (`WorldMetadata::next_entity_id`) when a world loads.
///
/// `observe_id` only sees records whose chunks have streamed in, so without
/// the counter the first `alloc_id` in a freshly loaded world could reuse an
/// id that belongs to an entity in a distant, unloaded chunk. Keyed on
/// `is_added` rather than `ids_seeded` so a lingering `TerrainWorld` from a
/// world being switched away can't seed the next world's fresh registry.
pub fn seed_placed_ids(
    terrain_world: Option<Res<TerrainWorld>>,
    mut registry: ResMut<PlacedObjectRegistry>,
) {
    let Some(terrain_world) = terrain_world else {
        return;
    };
    if !terrain_world.is_added() {
        return;
    }
    registry.next_id = registry.next_id.max(terrain_world.metadata.next_entity_id);
    registry.ids_seeded = true;
}

// ============================================================================
// Systems
// ============================================================================

/// Fulfills `AutoCollider` markers from dynamic plugins by attaching a static
/// trimesh collider hierarchy. The marker is removed after insertion so this
/// runs at most once per tagged entity.
pub fn apply_auto_colliders(mut commands: Commands, q: Query<Entity, Added<AutoCollider>>) {
    for entity in q.iter() {
        commands
            .entity(entity)
            .insert((
                RigidBody::Static,
                ColliderConstructorHierarchy::new(ColliderConstructor::TrimeshFromMesh),
            ))
            .remove::<AutoCollider>();
    }
}

/// Gizmo group for the placed-light markers, so the editor can hide them
/// (View ▸ Light gizmos) without touching any other gizmo.
#[derive(Default, Reflect, GizmoConfigGroup)]
pub struct LightGizmos;

/// Run condition: the light markers are switched on.
pub fn light_gizmos_enabled(store: Res<GizmoConfigStore>) -> bool {
    store.config::<LightGizmos>().0.enabled
}

/// Draw editor-only wireframe markers for placed lights, which otherwise have
/// no visual representation.
///
/// Deliberately immediate-mode [`Gizmos`] rather than child mesh entities: a
/// gizmo never appears in the mesh queries the lightmap baker walks, so light
/// markers can't accidentally cast baked shadows or get a lightmap atlas.
pub fn draw_light_gizmos(
    mut gizmos: Gizmos<LightGizmos>,
    placed: Query<(&PlacedObject, &GlobalTransform)>,
) {
    for (obj, gt) in placed.iter() {
        let pos = gt.translation();
        match &obj.kind {
            PlacedKind::PointLight { color, range, .. } => {
                let c = linear_color(*color);
                gizmos.sphere(pos, 0.15, c);
                gizmos.sphere(pos, *range, c.with_alpha(0.15));
            }
            PlacedKind::SpotLight {
                color,
                range,
                outer_angle,
                ..
            } => {
                let c = linear_color(*color);
                let dir = gt.forward().as_vec3();
                let tip = pos + dir * *range;
                gizmos.sphere(pos, 0.15, c);
                gizmos.line(pos, tip, c);
                gizmos.circle(
                    Isometry3d::new(tip, Quat::from_rotation_arc(Vec3::Z, dir)),
                    *range * outer_angle.tan(),
                    c.with_alpha(0.3),
                );
            }
            _ => {}
        }
    }
}

/// Saves all dirty object chunks alongside terrain saving — runs whenever the
/// editor sends a `SaveTerrainMessage`.
pub fn save_placed_objects(
    mut messages: MessageReader<crate::game::world::terrain::save::SaveTerrainMessage>,
    terrain_world: Option<Res<TerrainWorld>>,
    mut registry: ResMut<PlacedObjectRegistry>,
    prefabs: Res<PrefabLibrary>,
    placed_query: Query<(&PlacedObject, &Transform, Option<&ScriptBindings>)>,
    #[cfg(all(target_arch = "wasm32", feature = "opfs"))] _storage: Res<crate::storage::Storage>,
) {
    if messages.read().count() == 0 {
        return;
    }

    let Some(terrain_world) = terrain_world else {
        warn!("Cannot save objects: world not loaded");
        return;
    };

    if registry.dirty_chunks.is_empty() {
        return;
    }

    let dirty: Vec<(i32, i32)> = registry.dirty_chunks.drain().collect();
    info!("Saving {} dirty object chunk(s)", dirty.len());

    // Build the list of (file, serialized_bytes) pairs once, shared by both paths.
    let world_id = terrain_world.metadata.world_id.clone();
    let mut writes: Vec<(String, Vec<u8>, i32, i32)> = Vec::new();

    // Prefab members are expanded from their root, never stored; roots are
    // stored with freshly diffed overrides so member edits persist.
    let member_ids = prefab_member_ids(placed_query.iter().map(|(o, _, _)| o));
    for (cx, cy) in &dirty {
        let (cx, cy) = (*cx, *cy);
        let entities: Vec<PlacedEntityRecord> = placed_query
            .iter()
            .filter(|(obj, _, _)| obj.chunk == (cx, cy) && !member_ids.contains(&obj.id))
            .map(|(obj, transform, bindings)| {
                let mut record = obj.to_record(transform, bindings);
                refresh_instance_overrides(&mut record, &prefabs, &registry, &placed_query);
                record
            })
            .collect();

        let file = ChunkObjectsFile {
            version: CHUNK_OBJECTS_VERSION,
            chunk_x: cx,
            chunk_y: cy,
            entities,
        };

        match serialize_chunk_objects(&file) {
            Ok(bytes) => {
                let key = format!("worlds/{}/chunks/chunk_{}_{}.objects", world_id, cx, cy);
                writes.push((key, bytes, cx, cy));
            }
            Err(e) => error!("Failed to serialize objects for chunk ({cx}, {cy}): {e}"),
        }
    }

    #[cfg(not(all(target_arch = "wasm32", feature = "opfs")))]
    {
        let world_path = terrain_world.world_path.clone();
        for (_, bytes, cx, cy) in writes {
            let chunks_dir = world_path.join("chunks");
            if let Err(e) = fs::create_dir_all(&chunks_dir) {
                error!("Failed to create chunks dir: {e}");
                continue;
            }
            let path = world_path
                .join("chunks")
                .join(format!("chunk_{}_{}.objects", cx, cy));
            match fs::write(&path, &bytes) {
                Ok(()) => info!("Saved objects for chunk ({cx}, {cy})"),
                Err(e) => error!("Failed to save objects for chunk ({cx}, {cy}): {e}"),
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", feature = "opfs"))]
    {
        use wasm_bindgen_futures::spawn_local;
        let s = crate::storage::wasm::WasmStorage;
        spawn_local(async move {
            for (key, bytes, cx, cy) in writes {
                if let Err(e) = s.save(&key, &bytes).await {
                    log::error!("OPFS objects save failed for chunk ({cx}, {cy}): {e}");
                } else {
                    log::info!("Saved objects for chunk ({cx}, {cy}) to OPFS");
                }
            }
        });
    }
}

// ============================================================================
// I/O Helpers
// ============================================================================

/// Serialize a `ChunkObjectsFile` into the canonical binary frame
/// (magic + version + coords + len + rkyv + crc32).
/// Use this to produce bytes for writing to any backing store (fs, OPFS, etc.).
pub fn serialize_chunk_objects(file: &ChunkObjectsFile) -> Result<Vec<u8>, StorageError> {
    let rkyv_bytes = rkyv::to_bytes::<RkyvError>(file)
        .map_err(|e| StorageError::SerializationError(e.to_string()))?;
    let checksum = crc32fast::hash(&rkyv_bytes);

    let mut out = Vec::with_capacity(4 + 4 + 4 + 4 + 4 + rkyv_bytes.len() + 4);
    out.extend_from_slice(CHUNK_OBJECTS_MAGIC);
    out.extend_from_slice(&CHUNK_OBJECTS_VERSION.to_le_bytes());
    out.extend_from_slice(&file.chunk_x.to_le_bytes());
    out.extend_from_slice(&file.chunk_y.to_le_bytes());
    out.extend_from_slice(&(rkyv_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&rkyv_bytes);
    out.extend_from_slice(&checksum.to_le_bytes());
    Ok(out)
}

/// Parse a `ChunkObjectsFile` from raw bytes. Accepts v2–v4 (upgraded in
/// memory) and the current version. Used by the async `ChunkObjectsLoader`
/// and the OPFS load path.
pub fn parse_chunk_objects_from_bytes(bytes: &[u8]) -> Result<ChunkObjectsFile, StorageError> {
    use std::io::Read as StdRead;
    let mut cursor = std::io::Cursor::new(bytes);

    let mut magic = [0u8; 4];
    cursor.read_exact(&mut magic)?;
    if &magic != CHUNK_OBJECTS_MAGIC {
        return Err(StorageError::InvalidMagic);
    }

    let mut version_bytes = [0u8; 4];
    cursor.read_exact(&mut version_bytes)?;
    let version = u32::from_le_bytes(version_bytes);
    if !(2..=CHUNK_OBJECTS_VERSION).contains(&version) {
        return Err(StorageError::VersionMismatch {
            expected: CHUNK_OBJECTS_VERSION,
            found: version,
        });
    }

    let mut coord = [0u8; 4];
    cursor.read_exact(&mut coord)?; // chunk_x (i32)
    cursor.read_exact(&mut coord)?; // chunk_y (i32)

    let mut len_bytes = [0u8; 4];
    cursor.read_exact(&mut len_bytes)?;
    let data_len = u32::from_le_bytes(len_bytes) as usize;

    let mut data = vec![0u8; data_len];
    cursor.read_exact(&mut data)?;

    let mut checksum_bytes = [0u8; 4];
    cursor.read_exact(&mut checksum_bytes)?;
    let stored = u32::from_le_bytes(checksum_bytes);
    if stored != crc32fast::hash(&data) {
        return Err(StorageError::ChecksumMismatch);
    }

    if version == 2 {
        let archived = rkyv::access::<legacy::ArchivedChunkObjectsFileV2, RkyvError>(&data)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let old: legacy::ChunkObjectsFileV2 =
            rkyv::deserialize::<legacy::ChunkObjectsFileV2, RkyvError>(archived)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        return Ok(legacy::upgrade(old));
    }

    // v3 shares v4's layout exactly — only the meaning of light `intensity`
    // changed — so both parse with the v4 types; v3 is then fixed up.
    if version == 3 || version == 4 {
        let archived = rkyv::access::<legacy::ArchivedChunkObjectsFileV4, RkyvError>(&data)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let old: legacy::ChunkObjectsFileV4 =
            rkyv::deserialize::<legacy::ChunkObjectsFileV4, RkyvError>(archived)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let mut file = legacy::upgrade_v4(old);
        if version == 3 {
            legacy::rescale_v3_light_intensities(&mut file);
        }
        return Ok(file);
    }

    if version == 5 {
        let archived = rkyv::access::<legacy::ArchivedChunkObjectsFileV5, RkyvError>(&data)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let old: legacy::ChunkObjectsFileV5 =
            rkyv::deserialize::<legacy::ChunkObjectsFileV5, RkyvError>(archived)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        return Ok(legacy::upgrade_v5(old));
    }

    if version == 6 {
        let archived = rkyv::access::<legacy::ArchivedChunkObjectsFileV6, RkyvError>(&data)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let old: legacy::ChunkObjectsFileV6 =
            rkyv::deserialize::<legacy::ChunkObjectsFileV6, RkyvError>(archived)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        return Ok(legacy::upgrade_v6(old));
    }

    let archived = rkyv::access::<ArchivedChunkObjectsFile, RkyvError>(&data)
        .map_err(|e| StorageError::SerializationError(e.to_string()))?;
    let mut file: ChunkObjectsFile = rkyv::deserialize::<ChunkObjectsFile, RkyvError>(archived)
        .map_err(|e| StorageError::SerializationError(e.to_string()))?;
    file.version = CHUNK_OBJECTS_VERSION;

    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_api::{PropValue, ScriptProp};

    #[test]
    fn unique_name_counts_up_past_live_namesakes() {
        let live = |names: &[&str]| -> Vec<PlacedObject> {
            names
                .iter()
                .map(|n| PlacedObject {
                    id: 0,
                    chunk: (0, 0),
                    name: (*n).into(),
                    kind: PlacedKind::point_light(),
                    parent: None,
                    prefab: None,
                })
                .collect()
        };
        let name = |base, names: &[&str]| PlacedObject::unique_name(base, &live(names));

        assert_eq!(name("rock", &[]), "rock");
        assert_eq!(name("rock", &["tree"]), "rock");
        assert_eq!(name("rock", &["rock"]), "rock 1");
        assert_eq!(name("rock", &["rock", "rock 1"]), "rock 2");
        // A renamed one doesn't count, and a gap is reused.
        assert_eq!(name("rock", &["big rock", "rock 2"]), "rock");
        assert_eq!(name("rock", &["rock", "rock 2"]), "rock 1");
        // Duplicating a counted name counts on from its stem.
        assert_eq!(name("rock 1", &["rock", "rock 1"]), "rock 2");
        assert_eq!(name("Room 101", &["Room 101"]), "Room 1");
        // Unnamed entities count under the kind label they display.
        assert_eq!(name("Point Light", &[""]), "Point Light 1");
    }

    fn sample_current() -> ChunkObjectsFile {
        ChunkObjectsFile {
            version: CHUNK_OBJECTS_VERSION,
            chunk_x: -3,
            chunk_y: 7,
            entities: vec![
                PlacedEntityRecord {
                    id: 1,
                    name: "rock".into(),
                    position: [1.0, 2.0, 3.0],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [0.5, 0.5, 0.5],
                    kind: PlacedKind::Mesh {
                        asset_path: "meshes/rock/bigrock.gltf#Scene0".into(),
                        collider: ColliderMode::None,
                    },
                    scripts: vec![ScriptBinding {
                        plugin: "cafe-sim".into(),
                        script: "coffee_machine".into(),
                        props: vec![
                            ScriptProp {
                                key: "capacity".into(),
                                value: PropValue::Int(4),
                            },
                            ScriptProp {
                                key: "linked".into(),
                                value: PropValue::EntityRef(2),
                            },
                        ],
                    }],
                    parent: Some(9),
                    prefab: None,
                },
                PlacedEntityRecord {
                    id: 2,
                    name: String::new(),
                    position: [0.0, 4.0, 0.0],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 1.0, 1.0],
                    kind: PlacedKind::PointLight {
                        color: [1.0, 0.85, 0.6],
                        intensity: 100_000.0,
                        range: 14.0,
                        falloff: 3.5,
                        shadows: false,
                    },
                    scripts: Vec::new(),
                    parent: None,
                    prefab: None,
                },
                PlacedEntityRecord {
                    id: 9,
                    name: "props".into(),
                    position: [0.0, 0.0, 0.0],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 1.0, 1.0],
                    kind: PlacedKind::Group,
                    scripts: Vec::new(),
                    parent: None,
                    prefab: None,
                },
            ],
        }
    }

    /// Frame `payload` in the on-disk envelope with an arbitrary version tag.
    fn frame<
        T: for<'a> rkyv::Serialize<
                rkyv::api::high::HighSerializer<
                    rkyv::util::AlignedVec,
                    rkyv::ser::allocator::ArenaHandle<'a>,
                    RkyvError,
                >,
            >,
    >(
        payload: &T,
        version: u32,
        chunk: (i32, i32),
    ) -> Vec<u8> {
        let rkyv_bytes = rkyv::to_bytes::<RkyvError>(payload).unwrap();
        let checksum = crc32fast::hash(&rkyv_bytes);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(CHUNK_OBJECTS_MAGIC);
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&chunk.0.to_le_bytes());
        bytes.extend_from_slice(&chunk.1.to_le_bytes());
        bytes.extend_from_slice(&(rkyv_bytes.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&rkyv_bytes);
        bytes.extend_from_slice(&checksum.to_le_bytes());
        bytes
    }

    fn v4_light(id: u64, kind: legacy::PlacedKindV6) -> legacy::PlacedEntityRecordV4 {
        legacy::PlacedEntityRecordV4 {
            id,
            name: "lamp".into(),
            position: [0.0, 3.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            kind,
            scripts: Vec::new(),
        }
    }

    #[test]
    fn current_roundtrip_preserves_kinds_and_scripts() {
        let file = sample_current();
        let bytes = serialize_chunk_objects(&file).unwrap();
        let loaded = parse_chunk_objects_from_bytes(&bytes).unwrap();

        assert_eq!(loaded.version, CHUNK_OBJECTS_VERSION);
        assert_eq!(loaded.chunk_x, -3);
        assert_eq!(loaded.chunk_y, 7);
        assert_eq!(loaded.entities.len(), 3);

        let rock = &loaded.entities[0];
        assert_eq!(rock.name, "rock");
        assert_eq!(rock.parent, Some(9), "grouping survives a round trip");
        assert!(loaded.entities[2].kind.is_group());
        match &rock.kind {
            PlacedKind::Mesh {
                asset_path,
                collider,
            } => {
                assert_eq!(asset_path, "meshes/rock/bigrock.gltf#Scene0");
                assert_eq!(*collider, ColliderMode::None);
            }
            other => panic!("expected Mesh, got {other:?}"),
        }
        assert_eq!(rock.scripts.len(), 1);
        assert_eq!(rock.scripts[0].plugin, "cafe-sim");
        assert_eq!(rock.scripts[0].script, "coffee_machine");
        assert_eq!(rock.scripts[0].props.len(), 2);
        assert!(matches!(rock.scripts[0].props[0].value, PropValue::Int(4)));
        assert!(matches!(
            rock.scripts[0].props[1].value,
            PropValue::EntityRef(2)
        ));

        match &loaded.entities[1].kind {
            PlacedKind::PointLight {
                intensity, range, ..
            } => {
                assert_eq!(*intensity, 100_000.0);
                assert_eq!(*range, 14.0);
            }
            other => panic!("expected PointLight, got {other:?}"),
        }
    }

    /// Writes a frame in the exact v2 layout and checks it upgrades cleanly —
    /// this is the guard against breaking the `cafe` / `default` worlds.
    #[test]
    fn v2_file_upgrades_to_v3_mesh_records() {
        let old = legacy::ChunkObjectsFileV2 {
            version: 2,
            chunk_x: 1,
            chunk_y: -2,
            objects: vec![legacy::PlacedObjectRecordV2 {
                id: 42,
                asset_path: "meshes/rock/bigrock.gltf#Scene0".into(),
                position: [5.0, 6.0, 7.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [2.0, 2.0, 2.0],
            }],
        };

        let rkyv_bytes = rkyv::to_bytes::<RkyvError>(&old).unwrap();
        let checksum = crc32fast::hash(&rkyv_bytes);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(CHUNK_OBJECTS_MAGIC);
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&old.chunk_x.to_le_bytes());
        bytes.extend_from_slice(&old.chunk_y.to_le_bytes());
        bytes.extend_from_slice(&(rkyv_bytes.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&rkyv_bytes);
        bytes.extend_from_slice(&checksum.to_le_bytes());

        let loaded = parse_chunk_objects_from_bytes(&bytes).unwrap();
        assert_eq!(loaded.version, CHUNK_OBJECTS_VERSION);
        assert_eq!(loaded.chunk_x, 1);
        assert_eq!(loaded.chunk_y, -2);
        assert_eq!(loaded.entities.len(), 1);

        let e = &loaded.entities[0];
        assert_eq!(e.id, 42);
        assert_eq!(e.position, [5.0, 6.0, 7.0]);
        assert_eq!(e.scale, [2.0, 2.0, 2.0]);
        assert!(e.scripts.is_empty());
        match &e.kind {
            PlacedKind::Mesh {
                asset_path,
                collider,
            } => {
                assert_eq!(asset_path, "meshes/rock/bigrock.gltf#Scene0");
                assert_eq!(*collider, ColliderMode::Trimesh);
            }
            other => panic!("expected Mesh, got {other:?}"),
        }
    }

    /// A v3 file has v4's exact byte layout — only the meaning of light
    /// `intensity` changed — so it parses with the v4 types and gets its
    /// photometric intensities swapped for lightmap-unit ones. Everything
    /// else, including the lights' colour, range and cone, is preserved.
    #[test]
    fn v3_light_intensities_are_rescaled_on_load() {
        let old = legacy::ChunkObjectsFileV4 {
            version: 3,
            chunk_x: 0,
            chunk_y: 0,
            entities: vec![
                v4_light(
                    50,
                    legacy::PlacedKindV6::PointLight {
                        color: [1.0, 0.5, 0.25],
                        intensity: 100_000.0,
                        range: 9.0,
                        shadows: false,
                    },
                ),
                v4_light(
                    51,
                    legacy::PlacedKindV6::SpotLight {
                        color: [0.2, 0.4, 0.6],
                        intensity: 250_000.0,
                        range: 11.0,
                        inner_angle: 0.3,
                        outer_angle: 0.6,
                        shadows: true,
                    },
                ),
            ],
        };
        let loaded = parse_chunk_objects_from_bytes(&frame(&old, 3, (0, 0))).unwrap();
        assert_eq!(loaded.version, CHUNK_OBJECTS_VERSION);

        let point = &loaded.entities.iter().find(|e| e.id == 50).unwrap().kind;
        match point {
            PlacedKind::PointLight {
                color,
                intensity,
                range,
                ..
            } => {
                assert_eq!(*color, [1.0, 0.5, 0.25]);
                assert_eq!(*range, 9.0);
                assert!(*intensity < 10.0, "lumens must not survive: {intensity}");
            }
            other => panic!("expected a point light, got {other:?}"),
        }

        let spot = &loaded.entities.iter().find(|e| e.id == 51).unwrap().kind;
        match spot {
            PlacedKind::SpotLight {
                color,
                intensity,
                range,
                inner_angle,
                outer_angle,
                ..
            } => {
                assert_eq!(*color, [0.2, 0.4, 0.6]);
                assert_eq!(*range, 11.0);
                assert_eq!(*inner_angle, 0.3);
                assert_eq!(*outer_angle, 0.6);
                assert!(*intensity < 10.0, "lumens must not survive: {intensity}");
            }
            other => panic!("expected a spot light, got {other:?}"),
        }
    }

    /// v4 is what every released world is saved as: it must load with its
    /// light intensities untouched and no grouping.
    #[test]
    fn v4_file_upgrades_with_no_parents() {
        let old = legacy::ChunkObjectsFileV4 {
            version: 4,
            chunk_x: 2,
            chunk_y: 3,
            entities: vec![v4_light(
                50,
                legacy::PlacedKindV6::PointLight {
                    color: [1.0, 0.5, 0.25],
                    intensity: 1.5,
                    range: 9.0,
                    shadows: false,
                },
            )],
        };
        let loaded = parse_chunk_objects_from_bytes(&frame(&old, 4, (2, 3))).unwrap();
        assert_eq!(loaded.version, CHUNK_OBJECTS_VERSION);
        let lamp = &loaded.entities[0];
        assert_eq!(lamp.parent, None);
        assert_eq!(lamp.name, "lamp");
        match &lamp.kind {
            PlacedKind::PointLight {
                intensity, falloff, ..
            } => {
                assert_eq!(*intensity, 1.5);
                // Upgraded lights keep the curve they always had.
                assert_eq!(*falloff, PlacedKind::DEFAULT_FALLOFF);
            }
            other => panic!("expected a point light, got {other:?}"),
        }
    }

    /// v6 is what every world on disk was saved as before lights had a
    /// falloff. Its kinds live inside an enum whose archived shape changed,
    /// so this is the reader everything older than v7 funnels through.
    #[test]
    fn v6_file_upgrades_lights_with_the_default_falloff() {
        let old = legacy::ChunkObjectsFileV6 {
            version: 6,
            chunk_x: 0,
            chunk_y: 0,
            entities: vec![
                legacy::PlacedEntityRecordV6 {
                    id: 79,
                    name: "lamp".into(),
                    position: [-21.19, 2.5, 25.25],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 1.0, 1.0],
                    kind: legacy::PlacedKindV6::SpotLight {
                        color: [1.0, 0.9, 0.8],
                        intensity: 1.28,
                        range: 16.8,
                        inner_angle: 0.4,
                        outer_angle: 0.7,
                        shadows: false,
                    },
                    scripts: Vec::new(),
                    parent: None,
                    prefab: None,
                },
                legacy::PlacedEntityRecordV6 {
                    id: 80,
                    name: "shell".into(),
                    position: [0.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0; 3],
                    kind: legacy::PlacedKindV6::Mesh {
                        asset_path: "meshes/cafe/Cafe.gltf#Scene0".into(),
                        collider: ColliderMode::Trimesh,
                    },
                    scripts: Vec::new(),
                    parent: None,
                    prefab: Some(legacy::PrefabInstanceDataV6 {
                        name: "cafe-shell".into(),
                        member_ids: vec![(1, 81)],
                        overrides: vec![legacy::PrefabOverrideV6 {
                            local: 1,
                            removed: false,
                            transform: None,
                            name: None,
                            kind: Some(legacy::PlacedKindV6::Empty),
                            scripts: None,
                        }],
                    }),
                },
            ],
        };
        let loaded = parse_chunk_objects_from_bytes(&frame(&old, 6, (0, 0))).unwrap();
        assert_eq!(loaded.version, CHUNK_OBJECTS_VERSION);
        match &loaded.entities[0].kind {
            PlacedKind::SpotLight {
                falloff,
                inner_angle,
                range,
                ..
            } => {
                assert_eq!(*falloff, PlacedKind::DEFAULT_FALLOFF);
                assert_eq!(*inner_angle, 0.4);
                assert_eq!(*range, 16.8);
            }
            other => panic!("expected a spot light, got {other:?}"),
        }
        let inst = loaded.entities[1].prefab.as_ref().unwrap();
        assert_eq!(inst.member_ids, vec![(1, 81)]);
        assert_eq!(inst.overrides[0].kind, Some(PlacedKind::Empty));
    }

    /// v5 is what grouped worlds were saved as before prefabs existed: it
    /// must load with its parents intact and no instance data.
    #[test]
    fn v5_file_upgrades_with_no_prefabs() {
        let old = legacy::ChunkObjectsFileV5 {
            version: 5,
            chunk_x: 1,
            chunk_y: 1,
            entities: vec![legacy::PlacedEntityRecordV5 {
                id: 4,
                name: "rock".into(),
                position: [1.0, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                kind: legacy::PlacedKindV6::Mesh {
                    asset_path: "meshes/rock/bigrock.gltf#Scene0".into(),
                    collider: ColliderMode::Trimesh,
                },
                scripts: Vec::new(),
                parent: Some(9),
            }],
        };
        let loaded = parse_chunk_objects_from_bytes(&frame(&old, 5, (1, 1))).unwrap();
        assert_eq!(loaded.version, CHUNK_OBJECTS_VERSION);
        assert_eq!(loaded.entities[0].parent, Some(9));
        assert_eq!(loaded.entities[0].prefab, None);
    }

    #[test]
    fn unknown_version_is_rejected() {
        let file = sample_current();
        let mut bytes = serialize_chunk_objects(&file).unwrap();
        bytes[4..8].copy_from_slice(&99u32.to_le_bytes());
        assert!(matches!(
            parse_chunk_objects_from_bytes(&bytes),
            Err(StorageError::VersionMismatch { found: 99, .. })
        ));
    }

    #[test]
    fn corrupt_payload_fails_checksum() {
        let file = sample_current();
        let mut bytes = serialize_chunk_objects(&file).unwrap();
        let n = bytes.len();
        bytes[n - 8] ^= 0xFF;
        assert!(matches!(
            parse_chunk_objects_from_bytes(&bytes),
            Err(StorageError::ChecksumMismatch)
        ));
    }

    #[test]
    fn record_transform_roundtrips() {
        let t = Transform {
            translation: Vec3::new(1.0, 2.0, 3.0),
            rotation: Quat::from_rotation_y(0.75),
            scale: Vec3::splat(2.0),
        };
        let rec = PlacedEntityRecord::new(9, PlacedKind::mesh("a.gltf#Scene0"), &t);
        let back = rec.transform();
        assert!(back.translation.abs_diff_eq(t.translation, 1e-6));
        assert!(back.rotation.abs_diff_eq(t.rotation, 1e-6));
        assert!(back.scale.abs_diff_eq(t.scale, 1e-6));
    }
}

#[cfg(test)]
mod diag {
    /// Print the records in a chunk's `.objects` file. Diagnostic only:
    /// `OBJECTS=path cargo test dump_objects -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn dump_objects() {
        let path = std::env::var("OBJECTS").expect("set OBJECTS=<chunk_X_Y.objects>");
        let file = super::parse_chunk_objects_from_bytes(&std::fs::read(&path).unwrap()).unwrap();
        for r in &file.entities {
            println!(
                "id {:>3} {:<14} pos ({:7.2},{:6.2},{:7.2}) scale {:?} parent {:?} kind {:?}",
                r.id,
                r.name,
                r.position[0],
                r.position[1],
                r.position[2],
                r.scale,
                r.parent,
                r.kind
            );
        }
    }
}
