// See the note in the host crate's `lib.rs`: Bevy 0.19's `SystemParam` chains
// overflow the default 128-deep trait solver (here via `ToonMaterial`'s
// `AsBindGroup` params).
#![recursion_limit = "256"]

use bevy::prelude::*;
use std::collections::HashSet;

/// Re-export so the `add!` macro can reference bevy via `$crate::bevy`.
pub use bevy;

pub mod lifecycle;
pub mod plugin_files;
pub mod script;
pub mod sun_arc;
pub mod toon_curve;
pub mod toon_material;
pub mod unlit_material;
pub use plugin_files::{FileRead, PluginFiles};
pub use script::{
    LevelDataHooks, PropDef, PropDefault, PropValue, RegisteredScript, ScriptBinding,
    ScriptBindings, ScriptHydrateFn, ScriptProp, ScriptRegistry, ScriptSchema,
};
pub use sun_arc::{BOUNCE_KEY_TIMES, NOON, SunArc, TWILIGHT_SKY, TimeOfDay, bounce_key_weights};
pub use toon_curve::ToonCurve;
pub use toon_material::{
    DefaultToonLightmap, ProbeVolumeImages, TOON_DOUBLE_SIDED_DEF, ToonMaterial, ToonMaterialKey,
    ToonShading, ToonSource, ToonSurfaceUniform, create_default_toon_lightmap,
    create_probe_volume_images, dropped_gltf_features,
};
pub use unlit_material::{UnlitMaterial, UnlitUniform};

// ---------------------------------------------------------------------------
// Dynamic plugin interface
// ---------------------------------------------------------------------------

/// ABI version. Bump on any breaking change to [`DynamicPlugin`] or the
/// generated FFI entry points.
///
/// - 3: added the [`script`] module — [`ScriptRegistry`], [`ScriptBindings`],
///   and the level-data hooks.
/// - 4: split registration out of setup ([`DynamicPlugin::register`]) so a
///   plugin's scripts stay visible to the editor while its gameplay systems
///   are stopped. Added `plugin_register` to the generated FFI surface.
/// - 7: Bevy 0.18 → 0.20 upgrade. The shared bevy types behind every FFI
///   entry point changed (resources are components, `SceneRoot` is
///   `WorldAssetRoot`, extraction is generic over worlds) and the `add!`
///   macro now registers `Time` via `register_component`. A dylib built
///   against the 0.18/0.19 engine-api must be refused, not loaded.
/// - 8: dynamic lighting. [`BlobShadow`] and [`DynamicLit`] components;
///   `ToonMaterial` carries the probe volume bindings and `ToonShading`
///   (source + unlit) replaces its `use_lightmap` flag.
/// - 9: editor metadata on script schemas. `ScriptSchema::display_name` and
///   `PropDef { label, doc, range, speed }` — both structs cross the FFI
///   surface by value, so their layouts gate loading.
/// - 10: [`ConvertToToon`] is shared, so a plugin's own glTF scenes can ask
///   the host for the same toon conversion level objects get.
/// - 11: [`ToonShading`] carries the [`ToonCurve`], so the toon ramp is a
///   per-world setting rather than a constant compiled into the shaders.
///   The uniform grew a `vec4`, which every toon material shares.
/// - 12: [`UserSettings`] lost `edge_depth_sensitivity` /
///   `edge_normal_sensitivity`. The outline look is the host's `EdgeStyle`
///   now; the duplicate pair overrode the camera's values on a timing whim.
/// - 13: [`UserSettings`] lost `outline_visible` with the inert
///   `bevy_mod_outline` hover-outline system it belonged to (the screen-space
///   edge pass is the only outline now).
/// - 14: [`ToonMaterial`] is a standalone `Material` rather than an
///   `ExtendedMaterial<StandardMaterial, _>` extension; the `ToonMat` alias
///   is gone. Surface fields (`base_color`, `base_color_texture`,
///   `uv_transform`, `double_sided`) live on the material itself.
/// - 15: [`ToonShading`] is just `{ source, unlit }`. The sun, the toon
///   curve and the probe-lattice constants moved into the host scene pass's
///   per-scene uniform, so an environment change is one buffer write instead
///   of a rewrite of every toon material. `ToonShading::set_sun` is gone.
/// - 16: [`UnlitMaterial`] — the translucent unlit tint for ghosts, discs and
///   blob shadows, drawn by the host's scene pass. `StandardMaterial` is no
///   longer rendered at all (bevy's `PbrPlugin` is gone); a plugin that put
///   one on a mesh gets nothing on screen. `ToonMaterial` with
///   `shading.unlit = 1` is the opaque flat colour, this is the translucent
///   one.
/// - 17: [`PluginFiles`] — per-plugin persistent files, mirrored in memory by
///   the host (OPFS on the web). A plugin that writes them needs a host that
///   provides the resource.
/// - 18: [`GltfSurface`] replaces `MeshMaterial3d<StandardMaterial>` as what a
///   spawned glTF mesh carries, and [`ToonMaterial::with_surface_of`] /
///   [`dropped_gltf_features`] read bevy's `GltfMaterial`. `StandardMaterial`
///   no longer exists in the app at all.
/// - 19: [`ToonMaterial::alpha_blend`] (glTF `alphaMode: BLEND` — lit glass,
///   drawn in the scene pass's transparent layer, skipped by the bake's
///   occluder BVH) and the matching [`ToonMaterialKey`] field.
/// - 20: [`OutlineWeight`] — per-mesh override of the outline post-process's
///   automatic, size-based edge weighting.
/// - 21: [`TimeOfDay`] and [`SunArc`] — the time of day a plugin drives, and
///   the per-world arc it moves the sun along (`docs/archive/SUN_ARC_PLAN.md`).
/// - 22: [`ToonMaterial::sun_map`] / [`ToonMaterial::indirect`] and
///   [`ToonShading::baked`] — the sun-arc bake's extra lightmap layers.
pub const ENGINE_SCRIPTS_ABI_VERSION: u32 = 22;

/// A plugin exported from a dynamically loaded script dylib.
///
/// # Lifecycle
///
/// Two independent axes: *loaded* (the dylib is mapped) and *active* (its
/// gameplay systems are running). A plugin is loaded whenever the active
/// project declares it, but only active in [`EditorMode::Gameplay`] — so the
/// editor isn't fighting a plugin's keybinds and HUD panels while authoring.
///
/// ```text
///   load ──▶ register ──┬──▶ setup ──▶ (schedule ticks) ──▶ teardown ──┐
///                       │                                              │
///                       └──────────◀── deactivate / activate ──────────┘
/// ```
///
/// - [`register`](Self::register) runs on every load and hot-reload, in
///   **both** modes. Register scripts and level-data hooks here and nothing
///   else: nothing it does is undone until the plugin fully unloads.
/// - [`setup`](Self::setup) runs when the plugin becomes active. It populates
///   the plugin's schedule and may spawn entities and insert resources.
/// - [`teardown`](Self::teardown) runs when the plugin becomes inactive, and
///   before a hot-reload of an active plugin. Entities tagged with
///   [`ScriptOwned`] are despawned automatically by [`lifecycle::teardown`]
///   *after* `teardown` returns, so plugin-private components get their drop
///   fns called while the old code pages are still mapped.
///
/// Because deactivation runs the full teardown, switching back to the editor
/// **resets** a running gameplay session; re-entering gameplay starts the
/// plugin from scratch.
///
/// Script bindings hydrated onto level entities are *not* affected by
/// activation — they stay live in both modes, so placed plugin objects still
/// look right in the editor. Only a hot-reload dehydrates them.
///
/// Implementors are constructed via [`Default::default`] each time the host
/// invokes a lifecycle method, so don't store state on `self` — use Bevy
/// resources instead.
pub trait DynamicPlugin {
    /// Declare this plugin's scripts and level-data hooks.
    ///
    /// Runs in both editor and gameplay mode. Do not spawn entities or insert
    /// gameplay resources here — use [`setup`](Self::setup), which is paired
    /// with a teardown.
    fn register(&self, _world: &mut bevy::prelude::World, _registry: &mut script::ScriptRegistry) {}

    fn setup(&self, world: &mut bevy::prelude::World, schedule: &mut bevy::ecs::schedule::Schedule);

    fn teardown(&self, _world: &mut bevy::prelude::World) {}
}

/// Marker for entities owned by a specific dynamic plugin.
///
/// Tag any entity spawned by a plugin with `ScriptOwned { plugin: PLUGIN_NAME }`
/// (the [`add!`] macro generates `PLUGIN_NAME`). On hot-reload, the host's
/// teardown shim despawns every entity carrying a matching `ScriptOwned`,
/// which calls the dylib's component drop fns while its code is still mapped
/// and prevents the new dylib from inheriting orphaned entities whose
/// `ComponentId`s belong to the old load.
#[derive(Component, Clone, Debug)]
pub struct ScriptOwned {
    pub plugin: &'static str,
}

impl ScriptOwned {
    pub const fn new(plugin: &'static str) -> Self {
        Self { plugin }
    }
}

/// Tag a `WorldAssetRoot` (or any entity that will have a mesh hierarchy) to have
/// the host attach a static trimesh collider once. The host removes the marker
/// after fulfilling it, so the component is a one-shot request.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct AutoCollider;

/// Exports a type implementing [`DynamicPlugin`] from a plugin crate.
///
/// Always generates a `pub const PLUGIN_NAME` (use it for
/// `ScriptOwned::new(PLUGIN_NAME)`) and `pub fn plugin()`, the constructor a
/// statically linking host lists in its `StaticPlugins`.
///
/// With the calling crate's `dynamic` feature on (every plugin's default) it
/// also generates the dylib's FFI entry points — `plugin_register`,
/// `plugin_setup`, `plugin_teardown`, `plugin_name`, `plugin_abi_version`.
/// Those are off in static builds: every plugin exports the same symbol names,
/// so two plugins linked into one binary would collide.
/// `docs/STATIC_PLUGINS_PLAN.md`.
///
/// All FFI bodies are wrapped in [`std::panic::catch_unwind`] so a plugin
/// panic becomes a non-zero return code instead of unwinding across the FFI
/// boundary (UB on Windows, crashes with STATUS_FATAL_USER_CALLBACK_EXCEPTION).
///
/// # Example
/// ```ignore
/// use bevy::prelude::*;
/// use engine_api::{add, DynamicPlugin, ScriptOwned, PLUGIN_NAME};
///
/// #[derive(Default)]
/// pub struct ExamplePlugin;
///
/// impl DynamicPlugin for ExamplePlugin {
///     fn setup(&self, world: &mut World, schedule: &mut Schedule) {
///         world.spawn((MyComponent::default(), ScriptOwned::new(PLUGIN_NAME)));
///         schedule.add_systems(hello);
///     }
/// }
///
/// add!(ExamplePlugin, "example");
/// ```
#[macro_export]
macro_rules! add {
    ($plugin_type:ty, $plugin_name:literal) => {
        /// Stable name for this plugin. Use with `ScriptOwned::new(PLUGIN_NAME)`.
        pub const PLUGIN_NAME: &str = $plugin_name;

        /// Constructor for a statically linked build of this plugin; the host
        /// lists it in `StaticPlugins` under [`PLUGIN_NAME`].
        pub fn plugin() -> ::std::boxed::Box<dyn $crate::DynamicPlugin + Send + Sync> {
            ::std::boxed::Box::new(<$plugin_type as ::std::default::Default>::default())
        }

        #[cfg(feature = "dynamic")]
        const __PLUGIN_NAME_C: &[u8] = ::std::concat!($plugin_name, "\0").as_bytes();

        #[cfg(feature = "dynamic")]
        #[unsafe(no_mangle)]
        pub extern "C" fn plugin_name() -> *const ::std::os::raw::c_char {
            __PLUGIN_NAME_C.as_ptr() as *const ::std::os::raw::c_char
        }

        #[cfg(feature = "dynamic")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn plugin_register(
            world_ptr: *mut ::std::ffi::c_void,
        ) -> u32 {
            let result = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                let world = unsafe {
                    &mut *(world_ptr as *mut $crate::bevy::prelude::World)
                };
                // The host always inserts the registry, so not finding it means
                // this dylib resolved `ScriptRegistry` to a different TypeId:
                // it was built against different bevy/engine-api metadata.
                // Report that (code 2, like `plugin_setup`) rather than letting
                // `resource_scope` panic into an anonymous code 1.
                if !world.contains_resource::<$crate::ScriptRegistry>() {
                    ::std::eprintln!(
                        "[scripts] TypeId mismatch: ScriptRegistry not found from the DLL. \
                         It was compiled against different bevy metadata. Rebuild the \
                         full workspace and restart."
                    );
                    return 2;
                }
                let plugin = <$plugin_type as ::std::default::Default>::default();
                $crate::lifecycle::register(&plugin, world);
                0
            }));
            match result {
                Ok(code) => code,
                Err(_) => 1,
            }
        }

        #[cfg(feature = "dynamic")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn plugin_setup(
            world_ptr: *mut ::std::ffi::c_void,
            schedule_ptr: *mut ::std::ffi::c_void,
        ) -> u32 {
            let result = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                let world = unsafe {
                    &mut *(world_ptr as *mut $crate::bevy::prelude::World)
                };

                // ABI sanity check: confirm Time's TypeId resolves through the
                // host world's registry. Catches the case where bevy_dylib.dll
                // was rebuilt without restarting the host, which would silently
                // give us wrong ComponentIds.
                let dll_time_tid = ::std::any::TypeId::of::<$crate::bevy::time::Time>();
                // Bevy 0.19 made resources components, so resource
                // registration folded into `register_component`.
                let cid = world.register_component::<$crate::bevy::time::Time>();
                let has_resource = world.contains_resource::<$crate::bevy::time::Time>();
                ::std::eprintln!(
                    "[scripts] DLL Time TypeId={dll_time_tid:?} ComponentId={cid:?} resource_exists={has_resource}"
                );
                if !has_resource {
                    ::std::eprintln!(
                        "[scripts] TypeId mismatch: DLL's Time resource entity not found. \
                         The DLL was likely compiled against different bevy metadata. \
                         Rebuild the full workspace and restart."
                    );
                    return 2;
                }

                let schedule = unsafe {
                    &mut *(schedule_ptr as *mut $crate::bevy::ecs::schedule::Schedule)
                };
                let plugin = <$plugin_type as ::std::default::Default>::default();
                <$plugin_type as $crate::DynamicPlugin>::setup(&plugin, world, schedule);
                0
            }));
            match result {
                Ok(code) => code,
                Err(_) => 1,
            }
        }

        #[cfg(feature = "dynamic")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn plugin_teardown(
            world_ptr: *mut ::std::ffi::c_void,
        ) -> u32 {
            let result = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                let world = unsafe {
                    &mut *(world_ptr as *mut $crate::bevy::prelude::World)
                };

                let plugin = <$plugin_type as ::std::default::Default>::default();
                $crate::lifecycle::teardown(&plugin, PLUGIN_NAME, world);
                0
            }));
            match result {
                Ok(code) => code,
                Err(_) => 1,
            }
        }

        #[cfg(feature = "dynamic")]
        #[unsafe(no_mangle)]
        pub extern "C" fn plugin_abi_version() -> u32 {
            $crate::ENGINE_SCRIPTS_ABI_VERSION
        }
    };
}

// ---------------------------------------------------------------------------
// App states
// ---------------------------------------------------------------------------

#[derive(Default, Clone, Copy, PartialEq, Eq, Hash, Debug, States)]
pub enum AppState {
    MainMenu,
    InGame,
    #[default]
    Starting,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Hash, Debug, States)]
pub enum SimulationState {
    #[default]
    Running,
    Paused,
}

// ---------------------------------------------------------------------------
// Core components
// ---------------------------------------------------------------------------

/// Marker for the player entity.
#[derive(Component)]
pub struct Player;

/// Marker for the player's collider child entity.
#[derive(Component)]
pub struct PlayerCollider;

/// Marker for all in-game entities (despawned on exit).
#[derive(Component)]
pub struct GameEntity;

/// A moving object that should carry a soft dark disc on whatever is under
/// it. All *static* shadows are baked into lightmaps, so without this a
/// character stands on sunlit ground with no visual contact at all.
///
/// Put it on the object's root. The host spawns and drives a separate disc
/// entity: an avian ray straight down from the root (ignoring the root's own
/// colliders) finds the surface — terrain or a placed floor — and the disc
/// sits on it, aligned to the hit normal, scaled by `radius` and shrinking
/// with height above the surface until it vanishes at `fade_height`.
#[derive(Component, Debug, Clone, Copy)]
pub struct BlobShadow {
    /// Disc radius in metres when the object is on the ground.
    pub radius: f32,
    /// Height above the surface at which the disc has shrunk to nothing.
    pub fade_height: f32,
}

impl BlobShadow {
    pub fn with_radius(radius: f32) -> Self {
        Self {
            radius,
            fade_height: 4.0,
        }
    }
}

/// Ask the host to re-dress a glTF scene in toon materials once it has
/// spawned: every sub-mesh's [`GltfSurface`] is replaced by a
/// [`ToonMaterial`] carrying its colour, texture and sidedness
/// ([`ToonMaterial::with_surface_of`]), and the marker is removed. Put it on
/// the `WorldAssetRoot` entity. Without [`DynamicLit`] the scene is treated as static level
/// geometry and shades from a baked lightmap (white until one is applied);
/// with it, from the probe volume at its own position — and then every
/// instance of one glTF material shares one toon material, so identical
/// pieces batch into one draw.
///
/// Plugins spawning scenes at runtime (furniture, props) want
/// `(ConvertToToon, DynamicLit)`. A translucent preview cannot be toon
/// (toon is always opaque) — dress it in an [`UnlitMaterial`] instead.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct ConvertToToon;

/// The glTF material a spawned mesh primitive was authored with.
///
/// Bevy 0.20's glTF loader is renderer-agnostic: it produces a
/// [`GltfMaterial`](bevy::gltf::GltfMaterial) asset per material and leaves
/// attaching *a* material component to glTF extension handlers (`PbrPlugin`'s
/// handler is what used to put `MeshMaterial3d<StandardMaterial>` on every
/// primitive). The host's handler puts this on every primitive instead, and
/// nothing renders it: the conversion ([`ConvertToToon`]) reads it to build
/// the mesh's [`ToonMaterial`] and removes it, and a plugin dressing meshes
/// by hand should remove it too, so the glTF material asset isn't kept alive
/// for nothing.
///
/// Reflected because it is authored into the glTF's `WorldAsset` and bevy's
/// spawner copies components by reflection — an unregistered one panics the
/// spawn. The host registers it alongside its handler.
#[derive(Component, Debug, Clone, Reflect)]
#[reflect(Component, Clone)]
pub struct GltfSurface(pub Handle<bevy::gltf::GltfMaterial>);

/// A scene root whose meshes move through the world and should be lit from
/// the irradiance probe volume rather than a baked lightmap. Put it beside
/// [`ConvertToToon`]; the conversion then builds every sub-mesh's toon
/// material with [`ToonSource::ProbeVolume`]. Plugins that build toon
/// materials by hand pick the source directly in [`ToonMaterial::new`].
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct DynamicLit;

/// How strongly the outline post-process draws this mesh — an override of the
/// automatic size rule (ABI 20).
///
/// By default every mesh instance gets a weight from its world-space size
/// (small things like grass tufts get faint lines, buildings full ones — the
/// thresholds are `EdgeStyle`'s, inspector → Edges). Put this on a mesh
/// entity, or any ancestor (a scene root a plugin spawned, a placed object),
/// to pin the weight instead; the nearest one up the hierarchy wins.
///
/// The weight scales the *whole* edge amount at pixels this mesh drew, but
/// the outline pass reads the strongest weight in its sampling neighbourhood,
/// so a faint object's silhouette against a full-weight surface (terrain, a
/// wall, the sky) still draws at full strength — only edges interior to the
/// faint object (creases, blade-over-blade steps) are suppressed. Hardware
/// grants 4 levels: the weight rides the normal prepass target's 2-bit alpha
/// (`docs/EDGE_DETECTION.md`).
#[derive(Component, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum OutlineWeight {
    /// No outlines of this mesh's own.
    None,
    /// A third strength: barely-there lines.
    Faint,
    /// Two-thirds strength.
    Reduced,
    /// Today's look; what every mesh had before weights existed.
    #[default]
    Full,
}

impl OutlineWeight {
    /// The 2-bit level the scene pass packs into its instance flags:
    /// weight = level / 3.
    pub fn level(self) -> u32 {
        match self {
            OutlineWeight::None => 0,
            OutlineWeight::Faint => 1,
            OutlineWeight::Reduced => 2,
            OutlineWeight::Full => 3,
        }
    }
}

/// Player physics state.
#[derive(Component, Debug)]
pub struct CharacterState {
    pub velocity: Vec3,
    pub grounded: bool,
    pub ground_normal: Vec3,
}

impl Default for CharacterState {
    fn default() -> Self {
        Self {
            velocity: Vec3::ZERO,
            grounded: false,
            ground_normal: Vec3::Y,
        }
    }
}

/// Camera orientation (attached to the camera entity).
#[derive(Component, Debug, Default)]
pub struct PlayerCamera {
    pub yaw: f32,
    pub pitch: f32,
}

// ---------------------------------------------------------------------------
// Core resources
// ---------------------------------------------------------------------------

#[derive(Resource, Debug)]
pub struct SimulationConfig {
    pub speed: f32,
}

impl Default for SimulationConfig {
    fn default() -> Self {
        Self { speed: 1.0 }
    }
}

/// Stackable freeze on the player's input. While at least one holder is
/// registered, the engine suppresses mouse-look and movement input. Cursor
/// visibility/grab is a separate concern — manipulate `CursorOptions` directly.
///
/// Plugins should lock with their own `PLUGIN_NAME` and unlock with the same
/// key, so multiple holders compose cleanly (e.g. shop UI + cutscene).
#[derive(Resource, Default, Debug)]
pub struct InputLock {
    holders: HashSet<&'static str>,
}

impl InputLock {
    pub fn lock(&mut self, holder: &'static str) {
        self.holders.insert(holder);
    }

    pub fn unlock(&mut self, holder: &'static str) {
        self.holders.remove(holder);
    }

    /// Release a hold by name, for callers that only have a runtime string.
    ///
    /// The host needs this: holders are `&'static str` pointing into dylib
    /// pages, so when it deactivates a plugin it has only the plugin id to go
    /// on, never the original pointer.
    pub fn unlock_id(&mut self, holder: &str) {
        self.holders.remove(holder);
    }

    /// Drop every hold. Used when leaving gameplay mode, where all plugins
    /// deactivate at once.
    pub fn clear(&mut self) {
        self.holders.clear();
    }

    pub fn is_locked(&self) -> bool {
        !self.holders.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraView {
    FirstPerson,
    #[default]
    ThirdPerson,
}

impl std::fmt::Display for CameraView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CameraView::FirstPerson => write!(f, "First Person"),
            CameraView::ThirdPerson => write!(f, "Third Person"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MovementMode {
    FreeCam,
    #[default]
    FloorBased,
}

impl std::fmt::Display for MovementMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MovementMode::FreeCam => write!(f, "FreeCam"),
            MovementMode::FloorBased => write!(f, "Floor-Based"),
        }
    }
}

#[derive(Resource, Debug)]
pub struct UserSettings {
    pub crosshair_visible: bool,
    pub movement_mode: MovementMode,
    pub mouse_sensitivity: f32,
    pub movement_speed: f32,
    pub camera_view: CameraView,
    pub third_person_distance: f32,
    pub edge_detection_enabled: bool,
    pub physics_debug: bool,
    pub use_lightmap: bool,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            crosshair_visible: false,
            movement_mode: MovementMode::default(),
            mouse_sensitivity: 0.002,
            movement_speed: 0.5,
            camera_view: CameraView::FirstPerson,
            third_person_distance: 20.0,
            edge_detection_enabled: true,
            physics_debug: false,
            use_lightmap: true,
        }
    }
}

#[derive(Debug)]
pub struct SettingInfo {
    pub name: &'static str,
    pub keybind: &'static str,
    pub current_value: String,
}

impl UserSettings {
    pub fn get_settings_info(&self) -> Vec<SettingInfo> {
        vec![
            SettingInfo {
                name: "Crosshair",
                keybind: "Shift+T",
                current_value: if self.crosshair_visible { "ON" } else { "OFF" }.to_string(),
            },
            SettingInfo {
                name: "Movement Mode",
                keybind: "Shift+M",
                current_value: self.movement_mode.to_string(),
            },
            SettingInfo {
                name: "Mouse Sensitivity",
                keybind: "",
                current_value: format!("{:.3}", self.mouse_sensitivity),
            },
            SettingInfo {
                name: "Movement Speed",
                keybind: "",
                current_value: format!("{:.2}", self.movement_speed),
            },
            SettingInfo {
                name: "Camera View",
                keybind: "Shift+V",
                current_value: self.camera_view.to_string(),
            },
            SettingInfo {
                name: "Edge Detection",
                keybind: "F2",
                current_value: if self.edge_detection_enabled {
                    "ON"
                } else {
                    "OFF"
                }
                .to_string(),
            },
            SettingInfo {
                name: "Physics Debug",
                keybind: "Shift+P",
                current_value: if self.physics_debug { "ON" } else { "OFF" }.to_string(),
            },
            SettingInfo {
                name: "Lighting",
                keybind: "Shift+L",
                current_value: if self.use_lightmap { "BAKED" } else { "UNLIT" }.to_string(),
            },
        ]
    }

    pub fn toggle_crosshair(&mut self) {
        self.crosshair_visible = !self.crosshair_visible;
    }

    pub fn toggle_camera_view(&mut self) {
        self.camera_view = match self.camera_view {
            CameraView::FirstPerson => CameraView::ThirdPerson,
            CameraView::ThirdPerson => CameraView::FirstPerson,
        };
    }

    pub fn toggle_movement_mode(&mut self) {
        self.movement_mode = match self.movement_mode {
            MovementMode::FreeCam => MovementMode::FloorBased,
            MovementMode::FloorBased => MovementMode::FreeCam,
        };
    }

    pub fn toggle_edge_detection(&mut self) {
        self.edge_detection_enabled = !self.edge_detection_enabled;
    }

    pub fn toggle_physics_debug(&mut self) {
        self.physics_debug = !self.physics_debug;
    }

    pub fn toggle_use_lightmap(&mut self) {
        self.use_lightmap = !self.use_lightmap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_lock_composes_multiple_holders() {
        let mut lock = InputLock::default();
        assert!(!lock.is_locked());

        lock.lock("cafe-sim");
        lock.lock("cutscene");
        assert!(lock.is_locked());

        lock.unlock("cafe-sim");
        assert!(
            lock.is_locked(),
            "one holder releasing must not free input for the others"
        );

        lock.unlock("cutscene");
        assert!(!lock.is_locked());
    }

    #[test]
    fn unlock_id_releases_a_hold_taken_by_pointer() {
        // The host only ever has the plugin id as a runtime string: the
        // `&'static str` the plugin locked with points into dylib pages it
        // can't reconstruct. Removal therefore has to match on contents, not
        // on pointer identity.
        let mut lock = InputLock::default();
        lock.lock("cafe-sim");

        let id_from_manifest = String::from("cafe-sim");
        lock.unlock_id(&id_from_manifest);

        assert!(!lock.is_locked());
    }

    #[test]
    fn clear_drops_every_holder() {
        let mut lock = InputLock::default();
        lock.lock("cafe-sim");
        lock.lock("example");

        lock.clear();

        assert!(!lock.is_locked());
    }
}
