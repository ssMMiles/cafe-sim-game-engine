use avian3d::prelude::*;
use bevy::window::{CursorOptions, PrimaryWindow};
use bevy::{log, prelude::*};

use super::physics::{CHAR_HEIGHT, CHAR_RADIUS};
use crate::editor::EditorMode;
use crate::game::gfx::camera::{FALLBACK_TARGET_SIZE, gameplay_target_size, setup_camera};
use crate::game::gltf_loading::{ConvertToToon, DynamicLit};
use crate::game::world::objects::PlacedObjectRegistry;
use crate::game::world::streaming::StreamingState;
use engine_api::{
    BlobShadow, CharacterState, DefaultToonLightmap, GameEntity, ProbeVolumeImages,
    SimulationConfig, ToonMaterial, ToonSource,
};
pub use engine_api::{Player, PlayerCollider};

/// The player's glTF, with Idle / Jump / Run as animations 0 / 1 / 2 (read by
/// `animation.rs`). `None` until the game's own character exists: the player
/// is then a capsule matching its collider, in [`PLACEHOLDER_COLOR`].
pub const PLAYER_MODEL: Option<&str> = None;

/// The placeholder capsule's colour (warm cream, the house palette's).
const PLACEHOLDER_COLOR: Color = Color::srgb(0.93, 0.86, 0.74);

pub fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut toon_materials: ResMut<Assets<ToonMaterial>>,
    default_lightmap: Res<DefaultToonLightmap>,
    probes: Res<ProbeVolumeImages>,
    mut images: ResMut<Assets<Image>>,
    asset_server: Res<AssetServer>,
    mut cursor_options: Single<&mut CursorOptions>,
    mode: Res<State<EditorMode>>,
    window: Option<Single<&Window, With<PrimaryWindow>>>,
) {
    log::info!("Setting up the simulation environment");

    // Gameplay is FPS-style; the editor keeps a free cursor (its own
    // `OnEnter` hook frees it).
    if *mode.get() == EditorMode::Gameplay {
        cursor_options.grab_mode = bevy::window::CursorGrabMode::Locked;
        cursor_options.visible = false;
    }

    // Capsule length = cylindrical portion only (total height - 2 * radius)
    let capsule_cylinder_height = CHAR_HEIGHT - 2.0 * CHAR_RADIUS;
    let player = commands
        .spawn((
            GameEntity,
            Player,
            CharacterState::default(),
            Transform::default(),
            GlobalTransform::default(),
            Visibility::Inherited,
            RigidBody::Kinematic,
            // Shaded like the world around it — from the probe volume, since
            // it moves — with a blob for contact, the only shadow a moving
            // character casts.
            DynamicLit,
            BlobShadow::with_radius(CHAR_RADIUS * 1.8),
        ))
        .id();

    match PLAYER_MODEL {
        Some(path) => {
            let scene: Handle<WorldAsset> = asset_server.load(format!("{path}#Scene0"));
            commands
                .entity(player)
                .insert((WorldAssetRoot(scene), ConvertToToon));
        }
        None => {
            let material = toon_materials.add(
                ToonMaterial::new(ToonSource::ProbeVolume, default_lightmap.0.clone(), &probes)
                    .with_base_color(PLACEHOLDER_COLOR),
            );
            commands.entity(player).with_child((
                Mesh3d(meshes.add(Capsule3d::new(CHAR_RADIUS, capsule_cylinder_height))),
                MeshMaterial3d(material),
                Transform::from_translation(Vec3::Y * CHAR_HEIGHT * 0.5),
            ));
        }
    }

    // Offset the collider upward so its bottom aligns with the player's feet (entity origin).
    // avian centers the capsule at the child entity origin, so offset by half the total height.
    commands.entity(player).with_child((
        PlayerCollider,
        Collider::capsule(CHAR_RADIUS, capsule_cylinder_height),
        Transform::from_translation(Vec3::Y * CHAR_HEIGHT * 0.5),
    ));

    // The target is sized to the window from the start, so the first frame
    // after it appears is already 1:1 rather than a 1080p image stretched to
    // whatever the window happens to be.
    let target_size = window
        .as_deref()
        .map_or(FALLBACK_TARGET_SIZE, |w| gameplay_target_size(w));
    setup_camera(&mut commands, &mut images, target_size);
    commands.insert_resource(SimulationConfig::default());

    // Setup the game world
    crate::game::world::setup(
        &mut commands,
        &mut meshes,
        &mut toon_materials,
        &default_lightmap,
        &probes,
    );
}

pub fn exit(
    mut commands: Commands,
    game_entities: Query<Entity, With<GameEntity>>,
    mut cursor_options: Single<&mut CursorOptions>,
    mut registry: ResMut<PlacedObjectRegistry>,
    mut streaming_state: ResMut<StreamingState>,
    mut probe_store: ResMut<crate::game::world::probe_volume::ProbeStore>,
) {
    // Despawn all game entities (includes terrain chunks, placed objects, etc.)
    for entity in game_entities.iter() {
        commands.entity(entity).despawn();
    }

    // Cleanup the simulation environment
    commands.remove_resource::<SimulationConfig>();

    // Unlock cursor when exiting game
    cursor_options.grab_mode = bevy::window::CursorGrabMode::None;
    cursor_options.visible = true;

    // Hand the world's own state off to the world module — keeps resource
    // lifecycle owned by the systems that created it.
    crate::game::world::destroy(
        &mut commands,
        &mut registry,
        &mut streaming_state,
        &mut probe_store,
    );
}
