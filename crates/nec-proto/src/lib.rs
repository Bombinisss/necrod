//! Project Zomboid Build 42 application protocol.
//!
//! Packet ids are zero-based `PacketTypes.PacketType` ordinals. Integers and
//! floats use Java `ByteBuffer` byte order. Strings are a signed 16-bit byte
//! length followed by UTF-8 bytes.

use std::fmt;

/// IsoWorld.WorldVersion for current outgoing world records.
pub const WORLD_VERSION: i32 = 253;

pub mod animal;
pub mod chunk;
pub mod classes;
pub mod command;
pub mod connection;
pub mod equip;
pub mod firearm;
pub mod fluid;
pub mod health;
pub mod inventory;
pub mod item;
pub mod item_resource;
pub mod join;
pub mod lifecycle;
pub mod map_object;
pub mod player;
pub mod player_state;
pub mod reanimation;
pub mod region;
pub mod services;
pub mod table;
pub mod tails;
#[cfg(test)]
mod tails_tests;
pub mod timed_action;
pub mod vehicle;
pub mod map_symbols;
pub mod world_data;
pub mod world_dictionary;
pub mod world_item;
mod writer;
pub mod zombie;

pub use player::{
    default_survivor_desc, survivor_desc_full_name, survivor_desc_is_female, survivor_desc_profession,
    PlayerCharacter,
};

pub mod foraging;

pub const MARKER: u8 = 0x86;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketType {
    Checksum,
    Login,
    LoginQueueRequest,
    LoginQueueDone,
    LoadPlayerProfile,
    CreatePlayer,
    PlayerConnect,
    ConnectedPlayer,
    ConnectCoop,
    ConnectedCoop,
    AddXPMultiplier,
    HaloText,
    PlayerDeath,
    ChangeSafety,
    GameCharacterAttachedItem,
    VariableSync,
    HiddenAuthors,
    ForageItemFound,
    ForageRequestZone,
    ForagePool,
    ForageSpot,
    SlowFactor,
    ZombieStagger,
    ZombieDeath,
    ZombieFall,
    ZombieHitPlayer,
    AddCorpseToMap,
    PlayerUpdateReliable,
    PlayerUpdateUnreliable,
    PlayerDataRequest,
    State,
    PlayerTimeout,
    ZombieList,
    ZombieSimulationUnreliable,
    ZombieSimulationReliable,
    ZombieSynchronizationUnreliable,
    ZombieSynchronizationReliable,
    ZombieDeleteOnClient,
    ZombieRequest,
    ZombieControl,
    SentChunk,
    RequestZipList,
    NotRequiredInZip,
    ChunkNotReady,
    RequestData,
    ZombieHelmetFalling,
    TimeSync,
    SetMultiplier,
    AccessDenied,
    StartPause,
    StopPause,
    MetaData,
    Ping,
    SpawnRegion,
    WorldMapPlayerPosition,
    WorldMap,
    ServerMap,
    SyncClock,
    ServerQuit,
    ClimateManagerPacket,
    WarStateSync,
    WarSync,
    InitPlayerChat,
    PlayerJoinChat,
    AddChatTab,
    PlayerConnectedToChat,
    ItemTransaction,
    AddInventoryItemToContainer,
    RemoveInventoryItemFromContainer,
    SyncItemDelete,
    RemoveContestedItemsFromInventory,
    PlayerInventory,
    InventoryRequestItem,
    InventoryRemoveItem,
    InventoryUpdateItem,
    ReplaceInventoryItemInContainer,
    ObjectModData,
    RequestItemsForContainer,
    ObjectChange,
    ChunkObjectStateResponse,
    ChunkObjectStateRequest,
    MetaGrid,
    SyncIsoObject,
    SyncCustomLightSettings,
    AddItemToMap,
    AddExplosiveTrap,
    RemoveItemFromSquare,
    NetTimedAction,
    HumanVisual,
    SyncClothing,
    SyncVisuals,
    Equip,
    PlayerDropHeldItems,
    PlayerHit,
    AttackCollisionCheck,
    ReceiveCommand,
    Teleport,
    ChatMessageToPlayer,
    BodyDamageUpdate,
    SyncPlayerStats,
    RequestMedicalCheck,
    AcceptMedicalCheck,
    RejectMedicalCheck,
    Helicopter,
    SmashWindow,
    EatFood,
    Drink,
    SneezeCough,
    SyncPerks,
    SyncEquippedRadioFreq,
    AddBlood,
    BloodSplatter,
    WakeUpPlayer,
    ReadAnnotedMap,
    RemoveCorpseFromMap,
    ZombieDescriptors,
    ItemStats,
    SyncItemActivated,
    SyncItemFields,
    SyncHandWeaponFields,
    SyncPlayerFields,
    ClothingWetness,
    PlayerDamage,
    BurnCorpse,
    EatBody,
    RemoveBlood,
    PlayerEmptyShot,
    ChangeTextColor,
    PlayerSteppedOnGlass,
    PlayerStats,
    PlayerHealth,
    PlayerInjuries,
    PlayerEffects,
    PlayerXp,
    HitStatistic,
    SandboxOptions,
    MessageForAdmin,
    WorldMessage,
    ReloadOptions,
    Kicked,
    SyncNonPvpZone,
    AddItemInInventory,
    Cheats,
    ExtraInfo,
    PlayerRole,
    DebugRemoveItem,
    ChangePlayerStats,
    NetworkUsers,
    PVPEvents,
    RequestNetworkUsers,
    NetworkUserAction,
    BanUnbanUserAction,
    TeleportUserAction,
    TeleportToHimUserAction,
    Roles,
    RequestRoles,
    RolesEdit,
    RequestUserLog,
    AddUserlog,
    RemoveUserlog,
    AddWarningPoint,
    FactionInvite,
    FactionAccept,
    FactionRemoveMember,
    FactionChangeOwner,
    FactionChangeTag,
    FactionChangeTitle,
    FactionDisband,
    FactionCreate,
    FactionSync,
    FactionStats,
    AddTicket,
    ViewedTicket,
    ViewTickets,
    RemoveTicket,
    ViewBannedIPs,
    ViewBannedSteamIDs,
    PlayerLeaveChat,
    ChatMessageFromPlayer,
    PlayerStartPMChat,
    RemoveChatTab,
    PlayerNotFound,
    SafehouseInvite,
    SafehouseAccept,
    SafehouseChangeMember,
    SafehouseChangeOwner,
    SafehouseChangeRespawn,
    SafehouseChangeTitle,
    SafehouseRelease,
    SafehouseClaim,
    SafezoneClaim,
    SafehouseSync,
    PopmanDebugCommand,
    ServerDebugInfo,
    ServerLOS,
    DebugStory,
    BodyPartSync,
    PlayerListensChannel,
    RadioPostSilenceEvent,
    WaveSignal,
    RadioServerData,
    RadioDeviceDataState,
    SyncRadioData,
    GameEntity,
    SyncEntityResource,
    Thump,
    AnimalCommand,
    AnimalOwnership,
    AnimalPacket,
    AnimalUpdateReliable,
    AnimalUpdateUnreliable,
    AnimalEvent,
    AnimalDeath,
    AnimalTracks,
    AddTrack,
    ManageAnimalTrackOnWorldMap,
    VehicleRequest,
    VehicleFullUpdate,
    VehicleUpdate,
    VehiclePhysicsReliable,
    VehiclePhysicsUnreliable,
    VehicleTowingAttach,
    VehicleTowingDetach,
    VehicleTowingState,
    VehicleRemove,
    VehicleCollide,
    VehiclePassengerPosition,
    VehiclePassengerRequest,
    VehiclePassengerResponse,
    VehicleEnter,
    VehicleExit,
    VehicleSwitchSeat,
    VehicleSoundAddVehicle,
    VehicleSoundRemoveVehicle,
    VehicleSoundUpdateVehicle,
    GeneralAction,
    BuildAction,
    FishingAction,
    AddObjectToMap,
    AddBrokenGlass,
    SledgehammerDestroy,
    SyncPlayerAlarmClock,
    SyncWorldAlarmClock,
    SyncExtendedPlacement,
    GlobalObjects,
    ReceiveModData,
    ReceiveContainerModData,
    GlobalModData,
    GlobalModDataRequest,
    SyncItemModData,
    AnimalHitPlayer,
    AnimalHitAnimal,
    AnimalHitThumpable,
    ZombieHitThumpable,
    VehicleHitZombie,
    VehicleHitPlayer,
    VehicleHitAnimal,
    PlaySound,
    RangedWeaponSound,
    LoopedRangedWeaponSound,
    WorldSoundPacket,
    AddAmbient,
    ZombieSound,
    PlayWorldSound,
    StopSound,
    PlaySoundEveryPlayer,
    Statistics,
    ScoreboardUpdate,
    Weather,
    StartRain,
    StopRain,
    SyncPuddles,
    IsoRegionServerPacket,
    IsoRegionClientRequestFullUpdate,
    SyncThumpable,
    ClientCommand,
    StartFire,
    StopFire,
    UpdateItemSprite,
    SendCustomColor,
    SyncCompost,
    GetModData,
    UpdateOverlaySprite,
    AddAlarm,
    StartFishSplash,
    FishingData,
    ToxicBuilding,
    ConstructedZone,
    RegisterZone,
    SyncZone,
    RequestTrading,
    AcceptTrading,
    RejectTrading,
    TradingUIAddItem,
    TradingUIRemoveItem,
    TradingUIUpdateState,
}

impl PacketType {
    pub fn id(self) -> u16 {
        match self {
            Self::Checksum => 0,
            Self::Login => 1,
            Self::LoginQueueRequest => 2,
            Self::LoginQueueDone => 3,
            Self::LoadPlayerProfile => 4,
            Self::CreatePlayer => 5,
            Self::PlayerConnect => 6,
            Self::ConnectedPlayer => 7,
            Self::ConnectCoop => 8,
            Self::ConnectedCoop => 9,
            Self::AddXPMultiplier => 20,
            Self::HaloText => 21,
            Self::PlayerDeath => 22,
            Self::ChangeSafety => 23,
            Self::GameCharacterAttachedItem => 25,
            Self::VariableSync => 26,
            Self::HiddenAuthors => 38,
            Self::ForageItemFound => 29,
            Self::ForageRequestZone => 30,
            Self::ForagePool => 31,
            Self::ForageSpot => 32,
            Self::SlowFactor => 54,
            Self::ZombieStagger => 52,
            Self::ZombieDeath => 53,
            Self::ZombieFall => 57,
            Self::ZombieHitPlayer => 159,
            Self::AddCorpseToMap => 131,
            Self::PlayerUpdateReliable => 13,
            Self::PlayerUpdateUnreliable => 14,
            Self::PlayerDataRequest => 15,
            Self::State => 87,
            Self::PlayerTimeout => 105,
            Self::ZombieList => 45,
            Self::ZombieSimulationUnreliable => 46,
            Self::ZombieSimulationReliable => 47,
            Self::ZombieSynchronizationUnreliable => 48,
            Self::ZombieSynchronizationReliable => 49,
            Self::ZombieDeleteOnClient => 50,
            Self::ZombieRequest => 51,
            Self::ZombieControl => 55,
            Self::SentChunk => 40,
            Self::RequestZipList => 41,
            Self::NotRequiredInZip => 42,
            Self::ChunkNotReady => 44,
            Self::RequestData => 43,
            Self::ZombieHelmetFalling => 99,
            Self::TimeSync => 100,
            Self::SetMultiplier => 101,
            Self::AccessDenied => 102,
            Self::StartPause => 103,
            Self::StopPause => 104,
            Self::MetaData => 110,
            Self::Ping => 116,
            Self::SpawnRegion => 117,
            Self::WorldMapPlayerPosition => 118,
            Self::WorldMap => 119,
            Self::ServerMap => 39,
            Self::SyncClock => 106,
            Self::ServerQuit => 108,
            Self::ClimateManagerPacket => 191,
            Self::WarStateSync => 267,
            Self::WarSync => 268,
            Self::InitPlayerChat => 269,
            Self::PlayerJoinChat => 270,
            Self::AddChatTab => 275,
            Self::PlayerConnectedToChat => 277,
            Self::ItemTransaction => 120,
            Self::AddInventoryItemToContainer => 125,
            Self::RemoveInventoryItemFromContainer => 126,
            Self::SyncItemDelete => 128,
            Self::RemoveContestedItemsFromInventory => 135,
            Self::PlayerInventory => 221,
            Self::InventoryRequestItem => 224,
            Self::InventoryRemoveItem => 225,
            Self::InventoryUpdateItem => 226,
            Self::RequestItemsForContainer => 134,
            Self::ObjectChange => 200,
            Self::ObjectModData => 199,
            Self::ReplaceInventoryItemInContainer => 127,
            Self::ChunkObjectStateResponse => 215,
            Self::ChunkObjectStateRequest => 216,
            Self::MetaGrid => 111,
            Self::SyncIsoObject => 197,
            Self::SyncCustomLightSettings => 214,
            Self::AddItemToMap => 129,
            Self::AddExplosiveTrap => 138,
            Self::RemoveItemFromSquare => 132,
            Self::NetTimedAction => 122,
            Self::GameEntity => 301,
            Self::SyncEntityResource => 302,
            Self::HumanVisual => 16,
            Self::SyncClothing => 17,
            Self::SyncVisuals => 18,
            Self::Equip => 19,
            Self::PlayerDropHeldItems => 33,
            Self::PlayerHit => 152,
            Self::AttackCollisionCheck => 173,
            Self::ReceiveCommand => 113,
            Self::Teleport => 223,
            Self::ChatMessageToPlayer => 273,
            Self::BodyDamageUpdate => 24,
            Self::SyncPlayerStats => 27,
            Self::RequestMedicalCheck => 35,
            Self::AcceptMedicalCheck => 36,
            Self::RejectMedicalCheck => 37,
            Self::Helicopter => 88,
            Self::SmashWindow => 89,
            Self::EatFood => 90,
            Self::Drink => 91,
            Self::RemoveCorpseFromMap => 133,
            Self::ZombieDescriptors => 202,
            Self::ItemStats => 136,
            Self::SyncItemActivated => 143,
            Self::SyncItemFields => 149,
            Self::SyncHandWeaponFields => 151,
            Self::SyncPlayerFields => 28,
            Self::ClothingWetness => 34,
            Self::PlayerDamage => 167,
            Self::BurnCorpse => 92,
            Self::EatBody => 97,
            Self::RemoveBlood => 95,
            Self::PlayerEmptyShot => 174,
            Self::ChangeTextColor => 213,
            Self::PlayerSteppedOnGlass => 175,
            Self::SneezeCough => 93,
            Self::SyncPerks => 209,
            Self::SyncEquippedRadioFreq => 210,
            Self::AddBlood => 94,
            Self::BloodSplatter => 201,
            Self::WakeUpPlayer => 96,
            Self::ReadAnnotedMap => 98,
            Self::PlayerStats => 168,
            Self::PlayerHealth => 169,
            Self::PlayerInjuries => 170,
            Self::PlayerEffects => 171,
            Self::PlayerXp => 172,
            Self::HitStatistic => 176,
            Self::SandboxOptions => 107,
            Self::MessageForAdmin => 109,
            Self::WorldMessage => 112,
            Self::ReloadOptions => 114,
            Self::Kicked => 115,
            Self::SyncNonPvpZone => 195,
            Self::AddItemInInventory => 220,
            Self::Cheats => 222,
            Self::ExtraInfo => 303,
            Self::PlayerRole => 304,
            Self::DebugRemoveItem => 305,
            Self::ChangePlayerStats => 227,
            Self::NetworkUsers => 228,
            Self::PVPEvents => 229,
            Self::RequestNetworkUsers => 230,
            Self::NetworkUserAction => 231,
            Self::BanUnbanUserAction => 232,
            Self::TeleportUserAction => 233,
            Self::TeleportToHimUserAction => 234,
            Self::Roles => 235,
            Self::RequestRoles => 236,
            Self::RolesEdit => 237,
            Self::RequestUserLog => 238,
            Self::AddUserlog => 239,
            Self::RemoveUserlog => 240,
            Self::AddWarningPoint => 241,
            Self::FactionInvite => 245,
            Self::FactionAccept => 246,
            Self::FactionRemoveMember => 247,
            Self::FactionChangeOwner => 248,
            Self::FactionChangeTag => 249,
            Self::FactionChangeTitle => 250,
            Self::FactionDisband => 251,
            Self::FactionCreate => 252,
            Self::FactionSync => 253,
            Self::FactionStats => 254,
            Self::AddTicket => 255,
            Self::ViewedTicket => 256,
            Self::ViewTickets => 257,
            Self::RemoveTicket => 258,
            Self::ViewBannedIPs => 259,
            Self::ViewBannedSteamIDs => 260,
            Self::PlayerLeaveChat => 271,
            Self::ChatMessageFromPlayer => 272,
            Self::PlayerStartPMChat => 274,
            Self::RemoveChatTab => 276,
            Self::PlayerNotFound => 278,
            Self::SafehouseInvite => 279,
            Self::SafehouseAccept => 280,
            Self::SafehouseChangeMember => 281,
            Self::SafehouseChangeOwner => 282,
            Self::SafehouseChangeRespawn => 283,
            Self::SafehouseChangeTitle => 284,
            Self::SafehouseRelease => 285,
            Self::SafehouseClaim => 286,
            Self::SafezoneClaim => 287,
            Self::SafehouseSync => 288,
            Self::PopmanDebugCommand => 289,
            Self::ServerDebugInfo => 290,
            Self::ServerLOS => 291,
            Self::DebugStory => 299,
            Self::BodyPartSync => 298,
            Self::WaveSignal => 292,
            Self::PlayerListensChannel => 293,
            Self::RadioPostSilenceEvent => 296,
            Self::RadioServerData => 294,
            Self::RadioDeviceDataState => 295,
            Self::SyncRadioData => 297,
            Self::Thump => 56,
            Self::AnimalCommand => 58,
            Self::AnimalOwnership => 59,
            Self::AnimalPacket => 60,
            Self::AnimalUpdateReliable => 61,
            Self::AnimalUpdateUnreliable => 62,
            Self::AnimalEvent => 63,
            Self::AnimalDeath => 64,
            Self::AnimalTracks => 65,
            Self::AddTrack => 66,
            Self::ManageAnimalTrackOnWorldMap => 67,
            Self::VehicleRequest => 68,
            Self::VehicleFullUpdate => 69,
            Self::VehicleUpdate => 70,
            Self::VehiclePhysicsReliable => 71,
            Self::VehiclePhysicsUnreliable => 72,
            Self::VehicleTowingAttach => 73,
            Self::VehicleTowingDetach => 74,
            Self::VehicleTowingState => 75,
            Self::VehicleRemove => 76,
            Self::VehicleCollide => 77,
            Self::VehiclePassengerPosition => 78,
            Self::VehiclePassengerRequest => 79,
            Self::VehiclePassengerResponse => 80,
            Self::VehicleEnter => 81,
            Self::VehicleExit => 82,
            Self::VehicleSwitchSeat => 83,
            Self::VehicleSoundAddVehicle => 84,
            Self::VehicleSoundRemoveVehicle => 85,
            Self::VehicleSoundUpdateVehicle => 86,
            Self::GeneralAction => 121,
            Self::BuildAction => 123,
            Self::FishingAction => 124,
            Self::AddObjectToMap => 130,
            Self::AddBrokenGlass => 137,
            Self::SledgehammerDestroy => 139,
            Self::SyncPlayerAlarmClock => 140,
            Self::SyncWorldAlarmClock => 141,
            Self::SyncExtendedPlacement => 142,
            Self::GlobalObjects => 144,
            Self::ReceiveModData => 145,
            Self::ReceiveContainerModData => 146,
            Self::GlobalModData => 147,
            Self::GlobalModDataRequest => 148,
            Self::SyncItemModData => 150,
            Self::AnimalHitPlayer => 160,
            Self::AnimalHitAnimal => 161,
            Self::AnimalHitThumpable => 162,
            Self::ZombieHitThumpable => 163,
            Self::VehicleHitZombie => 164,
            Self::VehicleHitPlayer => 165,
            Self::VehicleHitAnimal => 166,
            Self::PlaySound => 177,
            Self::RangedWeaponSound => 178,
            Self::LoopedRangedWeaponSound => 179,
            Self::WorldSoundPacket => 180,
            Self::AddAmbient => 181,
            Self::ZombieSound => 182,
            Self::PlayWorldSound => 183,
            Self::StopSound => 184,
            Self::PlaySoundEveryPlayer => 185,
            Self::Statistics => 186,
            Self::ScoreboardUpdate => 187,
            Self::Weather => 188,
            Self::StartRain => 189,
            Self::StopRain => 190,
            Self::SyncPuddles => 192,
            Self::IsoRegionServerPacket => 193,
            Self::IsoRegionClientRequestFullUpdate => 194,
            Self::SyncThumpable => 196,
            Self::ClientCommand => 198,
            Self::StartFire => 203,
            Self::StopFire => 204,
            Self::UpdateItemSprite => 205,
            Self::SendCustomColor => 206,
            Self::SyncCompost => 207,
            Self::GetModData => 208,
            Self::UpdateOverlaySprite => 211,
            Self::AddAlarm => 212,
            Self::StartFishSplash => 217,
            Self::FishingData => 218,
            Self::ToxicBuilding => 219,
            Self::ConstructedZone => 242,
            Self::RegisterZone => 243,
            Self::SyncZone => 244,
            Self::RequestTrading => 261,
            Self::AcceptTrading => 262,
            Self::RejectTrading => 263,
            Self::TradingUIAddItem => 264,
            Self::TradingUIRemoveItem => 265,
            Self::TradingUIUpdateState => 266,
        }
    }

    /// Stock 42.23.0 delivery mode, including client-originated packets.
    pub fn reliability(self) -> Reliability {
        match self {
            Self::Ping
            | Self::ZombieList
            | Self::ZombieSimulationUnreliable
            | Self::ZombieSynchronizationUnreliable
            | Self::AnimalPacket
            | Self::AnimalUpdateUnreliable
            | Self::VehiclePhysicsUnreliable
            | Self::PlayerEmptyShot
            | Self::PopmanDebugCommand
            | Self::ServerDebugInfo
            | Self::ServerLOS
            | Self::SneezeCough => Reliability::Unreliable,
            Self::PlayerUpdateUnreliable | Self::WorldMapPlayerPosition | Self::Statistics => Reliability::UnreliableSequenced,
            other if other.is_ordered() => Reliability::ReliableOrdered,
            _ => Reliability::Reliable,
        }
    }

    /// Stock priority (lower is earlier). Single-frame unreliable updates bypass the queue.
    pub fn send_priority(self) -> u8 {
        match self {
            Self::Ping
            | Self::LoginQueueRequest
            | Self::LoginQueueDone
            | Self::PlayerDeath
            | Self::ServerMap
            | Self::SentChunk
            | Self::NotRequiredInZip
            | Self::ZombieSimulationReliable
            | Self::ZombieSynchronizationReliable
            | Self::ZombieStagger
            | Self::ZombieDeath
            | Self::ZombieControl
            | Self::ZombieFall
            | Self::AnimalOwnership
            | Self::AnimalUpdateReliable
            | Self::AnimalDeath
            | Self::State
            | Self::TimeSync
            | Self::AccessDenied
            | Self::ServerQuit
            | Self::Kicked
            | Self::GlobalModData
            | Self::GlobalModDataRequest
            | Self::PlayerHit
            | Self::ZombieHitPlayer
            | Self::AnimalHitPlayer
            | Self::AnimalHitAnimal
            | Self::AnimalHitThumpable
            | Self::ZombieHitThumpable
            | Self::VehicleHitZombie
            | Self::VehicleHitPlayer
            | Self::VehicleHitAnimal
            | Self::AttackCollisionCheck
            | Self::Teleport
            | Self::RadioPostSilenceEvent
            | Self::SyncRadioData => 0,
            Self::PlayerUpdateUnreliable
            | Self::ZombieSimulationUnreliable
            | Self::ZombieSynchronizationUnreliable
            | Self::AnimalPacket
            | Self::AnimalUpdateUnreliable
            | Self::AnimalEvent
            | Self::ManageAnimalTrackOnWorldMap
            | Self::VehiclePhysicsUnreliable
            | Self::VehicleSoundAddVehicle
            | Self::VehicleSoundRemoveVehicle
            | Self::VehicleSoundUpdateVehicle
            | Self::WakeUpPlayer
            | Self::SetMultiplier
            | Self::MessageForAdmin
            | Self::WorldMessage
            | Self::ReceiveCommand
            | Self::SyncItemModData
            | Self::BurnCorpse
            | Self::RemoveBlood
            | Self::PlayerEmptyShot
            | Self::DebugStory
            | Self::SendCustomColor
            | Self::PlayerSteppedOnGlass
            | Self::PlayerDamage
            | Self::PlayerStats
            | Self::PlayerHealth
            | Self::PlayerInjuries
            | Self::PlayerEffects
            | Self::PlayerXp
            | Self::HitStatistic
            | Self::ObjectModData
            | Self::GetModData
            | Self::NetworkUsers
            | Self::PVPEvents
            | Self::RequestNetworkUsers
            | Self::NetworkUserAction
            | Self::Roles
            | Self::RequestRoles
            | Self::RolesEdit
            | Self::RequestUserLog
            | Self::AddUserlog
            | Self::RemoveUserlog
            | Self::AddWarningPoint
            | Self::SyncZone
            | Self::AddTicket
            | Self::ViewedTicket
            | Self::ViewTickets
            | Self::AddXPMultiplier
            | Self::RemoveTicket => 2,
            Self::SneezeCough
            | Self::AddBlood
            | Self::Statistics
            | Self::FactionStats => 3,
            _ => 1,
        }
    }

    /// Stock ordering stream. Unordered frames have no channel on the wire.
    pub fn ordering_channel(self) -> u8 {
        match self {
            Self::PlayerDropHeldItems
            | Self::AnimalCommand
            | Self::ItemTransaction
            | Self::GeneralAction
            | Self::NetTimedAction
            | Self::BuildAction
            | Self::FishingAction
            | Self::AddInventoryItemToContainer
            | Self::RemoveInventoryItemFromContainer
            | Self::ReplaceInventoryItemInContainer
            | Self::SyncItemDelete
            | Self::AddItemToMap
            | Self::AddObjectToMap
            | Self::RemoveItemFromSquare
            | Self::SyncItemActivated
            | Self::ObjectModData
            | Self::DebugRemoveItem => 1,
            Self::ServerMap => 4,
            Self::PlayerUpdateReliable
            | Self::PlayerUpdateUnreliable => 5,
            Self::AnimalOwnership => 7,
            Self::PlayerInjuries => 9,
            Self::PlayerDamage => 10,
            Self::PlayerXp => 11,
            Self::PlayerStats => 12,
            Self::PlayerEffects => 13,
            Self::PlayerHealth => 14,
            _ => 0,
        }
    }

    pub fn is_ordered(self) -> bool {
        matches!(
            self,
            Self::Checksum
                | Self::Login
                | Self::LoginQueueRequest
                | Self::LoginQueueDone
                | Self::VariableSync
                | Self::HiddenAuthors
                | Self::SyncRadioData
                | Self::StartPause
                | Self::StopPause
                | Self::LoadPlayerProfile
                | Self::CreatePlayer
                | Self::PlayerConnect
                | Self::Cheats
                | Self::ExtraInfo
                | Self::PlayerRole
                | Self::DebugRemoveItem
                | Self::TradingUIAddItem
                | Self::TradingUIRemoveItem
                | Self::TradingUIUpdateState
                | Self::ConnectedPlayer
                | Self::ServerMap
                | Self::ItemTransaction
                | Self::AddInventoryItemToContainer
                | Self::RemoveInventoryItemFromContainer
                | Self::SyncItemDelete
                | Self::ReplaceInventoryItemInContainer
                | Self::ObjectModData
                | Self::ObjectChange
                | Self::AddItemToMap
                | Self::RemoveItemFromSquare
                | Self::NetTimedAction
                | Self::GameEntity
                | Self::SyncEntityResource
                | Self::SyncClothing
                | Self::SyncVisuals
                | Self::Equip
                | Self::PlayerDropHeldItems
                | Self::AttackCollisionCheck
                | Self::PlayerHit
                | Self::ReceiveCommand
                | Self::PlayerDeath
                | Self::ZombieStagger
                | Self::ZombieDeath
                | Self::ZombieFall
                | Self::ZombieHitPlayer
                | Self::AddCorpseToMap
                | Self::State
                | Self::PlayerUpdateReliable
                | Self::ItemStats
                | Self::SyncItemActivated
                | Self::PlayerDamage
                | Self::PlayerStats
                | Self::PlayerHealth
                | Self::PlayerInjuries
                | Self::PlayerEffects
                | Self::BanUnbanUserAction
                | Self::TeleportUserAction
                | Self::TeleportToHimUserAction
                | Self::PlayerXp
                | Self::AnimalCommand
                | Self::AnimalOwnership
                | Self::AnimalDeath
                | Self::VehicleFullUpdate
                | Self::VehicleUpdate
                | Self::VehicleTowingAttach
                | Self::VehicleTowingDetach
                | Self::VehicleRemove
                | Self::VehicleEnter
                | Self::VehicleExit
                | Self::VehicleSwitchSeat
                | Self::GeneralAction
                | Self::BuildAction
                | Self::FishingAction
                | Self::AddObjectToMap
                | Self::AnimalHitPlayer
                | Self::AnimalHitAnimal
                | Self::AnimalHitThumpable
                | Self::ZombieHitThumpable
                | Self::VehicleHitZombie
                | Self::VehicleHitPlayer
                | Self::VehicleHitAnimal
        )
    }

    pub fn from_id(id: u16) -> Option<Self> {
        Some(match id {
            0 => Self::Checksum,
            1 => Self::Login,
            2 => Self::LoginQueueRequest,
            3 => Self::LoginQueueDone,
            4 => Self::LoadPlayerProfile,
            5 => Self::CreatePlayer,
            6 => Self::PlayerConnect,
            7 => Self::ConnectedPlayer,
            8 => Self::ConnectCoop,
            9 => Self::ConnectedCoop,
            20 => Self::AddXPMultiplier,
            21 => Self::HaloText,
            22 => Self::PlayerDeath,
            23 => Self::ChangeSafety,
            25 => Self::GameCharacterAttachedItem,
            26 => Self::VariableSync,
            38 => Self::HiddenAuthors,
            29 => Self::ForageItemFound,
            54 => Self::SlowFactor,
            30 => Self::ForageRequestZone,
            31 => Self::ForagePool,
            32 => Self::ForageSpot,
            52 => Self::ZombieStagger,
            53 => Self::ZombieDeath,
            57 => Self::ZombieFall,
            159 => Self::ZombieHitPlayer,
            131 => Self::AddCorpseToMap,
            13 => Self::PlayerUpdateReliable,
            14 => Self::PlayerUpdateUnreliable,
            15 => Self::PlayerDataRequest,
            87 => Self::State,
            105 => Self::PlayerTimeout,
            45 => Self::ZombieList,
            46 => Self::ZombieSimulationUnreliable,
            47 => Self::ZombieSimulationReliable,
            48 => Self::ZombieSynchronizationUnreliable,
            49 => Self::ZombieSynchronizationReliable,
            50 => Self::ZombieDeleteOnClient,
            51 => Self::ZombieRequest,
            55 => Self::ZombieControl,
            39 => Self::ServerMap,
            40 => Self::SentChunk,
            41 => Self::RequestZipList,
            42 => Self::NotRequiredInZip,
            44 => Self::ChunkNotReady,
            43 => Self::RequestData,
            99 => Self::ZombieHelmetFalling,
            100 => Self::TimeSync,
            101 => Self::SetMultiplier,
            102 => Self::AccessDenied,
            103 => Self::StartPause,
            104 => Self::StopPause,
            110 => Self::MetaData,
            116 => Self::Ping,
            117 => Self::SpawnRegion,
            118 => Self::WorldMapPlayerPosition,
            119 => Self::WorldMap,
            106 => Self::SyncClock,
            108 => Self::ServerQuit,
            191 => Self::ClimateManagerPacket,
            267 => Self::WarStateSync,
            268 => Self::WarSync,
            269 => Self::InitPlayerChat,
            270 => Self::PlayerJoinChat,
            275 => Self::AddChatTab,
            277 => Self::PlayerConnectedToChat,
            120 => Self::ItemTransaction,
            125 => Self::AddInventoryItemToContainer,
            126 => Self::RemoveInventoryItemFromContainer,
            128 => Self::SyncItemDelete,
            135 => Self::RemoveContestedItemsFromInventory,
            221 => Self::PlayerInventory,
            224 => Self::InventoryRequestItem,
            225 => Self::InventoryRemoveItem,
            226 => Self::InventoryUpdateItem,
            134 => Self::RequestItemsForContainer,
            200 => Self::ObjectChange,
            199 => Self::ObjectModData,
            127 => Self::ReplaceInventoryItemInContainer,
            215 => Self::ChunkObjectStateResponse,
            216 => Self::ChunkObjectStateRequest,
            111 => Self::MetaGrid,
            197 => Self::SyncIsoObject,
            214 => Self::SyncCustomLightSettings,
            129 => Self::AddItemToMap,
            138 => Self::AddExplosiveTrap,
            132 => Self::RemoveItemFromSquare,
            122 => Self::NetTimedAction,
            301 => Self::GameEntity,
            302 => Self::SyncEntityResource,
            16 => Self::HumanVisual,
            17 => Self::SyncClothing,
            18 => Self::SyncVisuals,
            19 => Self::Equip,
            33 => Self::PlayerDropHeldItems,
            152 => Self::PlayerHit,
            173 => Self::AttackCollisionCheck,
            113 => Self::ReceiveCommand,
            223 => Self::Teleport,
            273 => Self::ChatMessageToPlayer,
            24 => Self::BodyDamageUpdate,
            27 => Self::SyncPlayerStats,
            35 => Self::RequestMedicalCheck,
            36 => Self::AcceptMedicalCheck,
            37 => Self::RejectMedicalCheck,
            88 => Self::Helicopter,
            89 => Self::SmashWindow,
            90 => Self::EatFood,
            91 => Self::Drink,
            133 => Self::RemoveCorpseFromMap,
            202 => Self::ZombieDescriptors,
            136 => Self::ItemStats,
            143 => Self::SyncItemActivated,
            149 => Self::SyncItemFields,
            151 => Self::SyncHandWeaponFields,
            28 => Self::SyncPlayerFields,
            34 => Self::ClothingWetness,
            167 => Self::PlayerDamage,
            92 => Self::BurnCorpse,
            97 => Self::EatBody,
            95 => Self::RemoveBlood,
            174 => Self::PlayerEmptyShot,
            213 => Self::ChangeTextColor,
            175 => Self::PlayerSteppedOnGlass,
            93 => Self::SneezeCough,
            209 => Self::SyncPerks,
            210 => Self::SyncEquippedRadioFreq,
            94 => Self::AddBlood,
            201 => Self::BloodSplatter,
            96 => Self::WakeUpPlayer,
            98 => Self::ReadAnnotedMap,
            168 => Self::PlayerStats,
            169 => Self::PlayerHealth,
            170 => Self::PlayerInjuries,
            171 => Self::PlayerEffects,
            172 => Self::PlayerXp,
            176 => Self::HitStatistic,
            107 => Self::SandboxOptions,
            109 => Self::MessageForAdmin,
            112 => Self::WorldMessage,
            114 => Self::ReloadOptions,
            115 => Self::Kicked,
            195 => Self::SyncNonPvpZone,
            220 => Self::AddItemInInventory,
            222 => Self::Cheats,
            303 => Self::ExtraInfo,
            304 => Self::PlayerRole,
            305 => Self::DebugRemoveItem,
            227 => Self::ChangePlayerStats,
            228 => Self::NetworkUsers,
            229 => Self::PVPEvents,
            230 => Self::RequestNetworkUsers,
            231 => Self::NetworkUserAction,
            232 => Self::BanUnbanUserAction,
            233 => Self::TeleportUserAction,
            234 => Self::TeleportToHimUserAction,
            235 => Self::Roles,
            236 => Self::RequestRoles,
            237 => Self::RolesEdit,
            238 => Self::RequestUserLog,
            239 => Self::AddUserlog,
            240 => Self::RemoveUserlog,
            241 => Self::AddWarningPoint,
            245 => Self::FactionInvite,
            246 => Self::FactionAccept,
            247 => Self::FactionRemoveMember,
            248 => Self::FactionChangeOwner,
            249 => Self::FactionChangeTag,
            250 => Self::FactionChangeTitle,
            251 => Self::FactionDisband,
            252 => Self::FactionCreate,
            253 => Self::FactionSync,
            254 => Self::FactionStats,
            255 => Self::AddTicket,
            256 => Self::ViewedTicket,
            257 => Self::ViewTickets,
            258 => Self::RemoveTicket,
            259 => Self::ViewBannedIPs,
            260 => Self::ViewBannedSteamIDs,
            271 => Self::PlayerLeaveChat,
            272 => Self::ChatMessageFromPlayer,
            274 => Self::PlayerStartPMChat,
            276 => Self::RemoveChatTab,
            278 => Self::PlayerNotFound,
            279 => Self::SafehouseInvite,
            280 => Self::SafehouseAccept,
            281 => Self::SafehouseChangeMember,
            282 => Self::SafehouseChangeOwner,
            283 => Self::SafehouseChangeRespawn,
            284 => Self::SafehouseChangeTitle,
            285 => Self::SafehouseRelease,
            286 => Self::SafehouseClaim,
            287 => Self::SafezoneClaim,
            288 => Self::SafehouseSync,
            289 => Self::PopmanDebugCommand,
            290 => Self::ServerDebugInfo,
            291 => Self::ServerLOS,
            299 => Self::DebugStory,
            298 => Self::BodyPartSync,
            292 => Self::WaveSignal,
            293 => Self::PlayerListensChannel,
            296 => Self::RadioPostSilenceEvent,
            294 => Self::RadioServerData,
            295 => Self::RadioDeviceDataState,
            297 => Self::SyncRadioData,
            56 => Self::Thump,
            58 => Self::AnimalCommand,
            59 => Self::AnimalOwnership,
            60 => Self::AnimalPacket,
            61 => Self::AnimalUpdateReliable,
            62 => Self::AnimalUpdateUnreliable,
            63 => Self::AnimalEvent,
            64 => Self::AnimalDeath,
            65 => Self::AnimalTracks,
            66 => Self::AddTrack,
            67 => Self::ManageAnimalTrackOnWorldMap,
            68 => Self::VehicleRequest,
            69 => Self::VehicleFullUpdate,
            70 => Self::VehicleUpdate,
            71 => Self::VehiclePhysicsReliable,
            72 => Self::VehiclePhysicsUnreliable,
            73 => Self::VehicleTowingAttach,
            74 => Self::VehicleTowingDetach,
            75 => Self::VehicleTowingState,
            76 => Self::VehicleRemove,
            77 => Self::VehicleCollide,
            78 => Self::VehiclePassengerPosition,
            79 => Self::VehiclePassengerRequest,
            80 => Self::VehiclePassengerResponse,
            81 => Self::VehicleEnter,
            82 => Self::VehicleExit,
            83 => Self::VehicleSwitchSeat,
            84 => Self::VehicleSoundAddVehicle,
            85 => Self::VehicleSoundRemoveVehicle,
            86 => Self::VehicleSoundUpdateVehicle,
            121 => Self::GeneralAction,
            123 => Self::BuildAction,
            124 => Self::FishingAction,
            130 => Self::AddObjectToMap,
            137 => Self::AddBrokenGlass,
            139 => Self::SledgehammerDestroy,
            140 => Self::SyncPlayerAlarmClock,
            141 => Self::SyncWorldAlarmClock,
            142 => Self::SyncExtendedPlacement,
            144 => Self::GlobalObjects,
            145 => Self::ReceiveModData,
            146 => Self::ReceiveContainerModData,
            147 => Self::GlobalModData,
            148 => Self::GlobalModDataRequest,
            150 => Self::SyncItemModData,
            160 => Self::AnimalHitPlayer,
            161 => Self::AnimalHitAnimal,
            162 => Self::AnimalHitThumpable,
            163 => Self::ZombieHitThumpable,
            164 => Self::VehicleHitZombie,
            165 => Self::VehicleHitPlayer,
            166 => Self::VehicleHitAnimal,
            177 => Self::PlaySound,
            178 => Self::RangedWeaponSound,
            179 => Self::LoopedRangedWeaponSound,
            180 => Self::WorldSoundPacket,
            181 => Self::AddAmbient,
            182 => Self::ZombieSound,
            183 => Self::PlayWorldSound,
            184 => Self::StopSound,
            185 => Self::PlaySoundEveryPlayer,
            186 => Self::Statistics,
            187 => Self::ScoreboardUpdate,
            188 => Self::Weather,
            189 => Self::StartRain,
            190 => Self::StopRain,
            192 => Self::SyncPuddles,
            193 => Self::IsoRegionServerPacket,
            194 => Self::IsoRegionClientRequestFullUpdate,
            196 => Self::SyncThumpable,
            198 => Self::ClientCommand,
            203 => Self::StartFire,
            204 => Self::StopFire,
            205 => Self::UpdateItemSprite,
            206 => Self::SendCustomColor,
            207 => Self::SyncCompost,
            208 => Self::GetModData,
            211 => Self::UpdateOverlaySprite,
            212 => Self::AddAlarm,
            217 => Self::StartFishSplash,
            218 => Self::FishingData,
            219 => Self::ToxicBuilding,
            242 => Self::ConstructedZone,
            243 => Self::RegisterZone,
            244 => Self::SyncZone,
            261 => Self::RequestTrading,
            262 => Self::AcceptTrading,
            263 => Self::RejectTrading,
            264 => Self::TradingUIAddItem,
            265 => Self::TradingUIRemoveItem,
            266 => Self::TradingUIUpdateState,
            _ => return None,
        })
    }
}

/// The four reliability modes of the catalog (`wire-formats.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reliability {
    /// RakNet 0: no reliable index.
    Unreliable,
    /// RakNet 1: sequenced without a reliable index.
    UnreliableSequenced,
    /// RakNet 2.
    Reliable,
    /// RakNet 3.
    ReliableOrdered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPacket<'a> {
    pub kind: PacketType,
    pub payload: &'a [u8],
}

impl<'a> AppPacket<'a> {
    pub fn decode(message: &'a [u8]) -> Result<Self, DecodeError> {
        if message.first().copied() != Some(MARKER) {
            return Err(DecodeError::BadMarker(message.first().copied()));
        }
        let id = u16::from_be_bytes([
            *message.get(1).ok_or(DecodeError::UnexpectedEnd)?,
            *message.get(2).ok_or(DecodeError::UnexpectedEnd)?,
        ]);
        Ok(Self {
            kind: PacketType::from_id(id).ok_or(DecodeError::UnknownPacket(id))?,
            payload: &message[3..],
        })
    }

    pub fn message(kind: PacketType, payload: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(3 + payload.len());
        message.push(MARKER);
        message.extend_from_slice(&kind.id().to_be_bytes());
        message.extend_from_slice(payload);
        message
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadPlayerProfile {
    pub exists: bool,
    pub player_index: u8,
}

impl LoadPlayerProfile {
    /// Server -> client: no saved character exists for this account yet.
    pub fn encode_missing(player_index: u8) -> Vec<u8> {
        vec![0, player_index]
    }

    pub fn encode_present(
        player_index: u8,
        username: &str,
        character: &PlayerCharacter,
    ) -> Vec<u8> {
        use crate::writer::{put_f32, put_i32};
        let mut out = vec![1, player_index];
        put_f32(&mut out, character.position.0);
        put_f32(&mut out, character.position.1);
        put_f32(&mut out, character.position.2);
        put_i32(&mut out, crate::player::WORLD_VERSION);
        out.push(0);
        write_utf(&mut out, username);
        let body = character.encode();
        put_i32(&mut out, body.len() as i32);
        out.extend(body);
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        if payload.len() < 2 {
            return Err(DecodeError::UnexpectedEnd);
        }
        Ok(Self {
            exists: payload[0] != 0,
            player_index: payload[1],
        })
    }
}

/// `CreatePlayer` (packet 5) as the client sends it.
///
/// `packet-spec.csv` rows 1-7 (`GameClient.client`): `i8 playerIndex`,
/// `utf16 spawnRegionName`, `SurvivorDesc.save`, `WornItems.save`,
/// `HumanVisual.save`, `i16 traitCount`, then that many trait strings.
/// Only the first three are needed to answer it, so the rest is left alone.
#[derive(Debug, Clone, PartialEq)]
pub struct CreatePlayerRequest {
    pub player_index: u8,
    pub spawn_region_name: String,
    /// Raw `SurvivorDesc.save` bytes, echoed back in the reply.
    pub descriptor: Vec<u8>,
    /// Rows 4 to 7: worn items, visual, traits. `None` when they do not decode (the
    /// character is then made without them and the caller says so).
    pub tail: Option<lifecycle::CreatePlayerTail>,
}

impl CreatePlayerRequest {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let player_index = reader.u8()?;
        let spawn_region_name = reader.utf()?;
        let rest = reader.rest();
        let length = player::survivor_desc_length(rest).ok_or(DecodeError::UnexpectedEnd)?;
        Ok(Self {
            player_index,
            spawn_region_name,
            descriptor: rest[..length].to_vec(),
            tail: lifecycle::CreatePlayerTail::decode(&rest[length..]).ok(),
        })
    }
}

/// `CreatePlayer` (packet 5) as the server sends it.
///
/// `packet-spec.csv` rows 8-9 (`GameServer.server`): `i8 playerIndex` then the
/// `IsoPlayer.save` payload. Rows 1-7 are the client branch and are never
/// written by a server.
#[derive(Debug, Clone, PartialEq)]
pub struct CreatePlayer {
    pub player_index: u8,
    pub character: PlayerCharacter,
}

impl CreatePlayer {
    pub fn encode(player_index: u8, character: &PlayerCharacter) -> Vec<u8> {
        let mut payload = vec![player_index];
        payload.extend_from_slice(&character.encode());
        payload
    }
}

/// GameServer.answerPing echoes the address and includes the querying
/// connection. GameClient.receivePing subtracts it for the ServerPinged event.
pub fn ping_reply(request: &[u8], connections: i32, maximum: i32) -> Result<Vec<u8>, DecodeError> {
    let mut reader = Reader::new(request);
    let address = reader.utf()?;
    reader.finish()?;
    let mut reply = Vec::with_capacity(request.len() + 8);
    writer::put_utf(&mut reply, &address);
    reply.extend_from_slice(&connections.to_be_bytes());
    reply.extend_from_slice(&maximum.to_be_bytes());
    Ok(reply)
}

/// `LoginQueueRequest` (packet 2, `QueuePacket`).
///
/// `packet-spec.csv` row 1 is a `MessageType` enum byte; the remaining rows are
/// queue/world statistics and are written only for `PlaceInQueue`. The client's
/// `LoadingQueueState` leaves the queue as soon as it sees
/// `ConnectionImmediate`, which carries no further fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueMessage {
    None = 0,
    ConnectionImmediate = 1,
    PlaceInQueue = 2,
}

impl QueueMessage {
    pub fn from_byte(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::None,
            1 => Self::ConnectionImmediate,
            2 => Self::PlaceInQueue,
            _ => return None,
        })
    }

    /// Server -> client: admit the player straight away, no queue.
    pub fn encode_connection_immediate() -> Vec<u8> {
        vec![Self::ConnectionImmediate as u8]
    }
}

/// Build 42.23 ConnectPacket.write sends only the local slot and chunk grid width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerConnect {
    pub player_index: u8,
    pub chunk_grid_width: u8,
}

impl PlayerConnect {
    pub fn encode(player_index: u8, chunk_grid_width: u8) -> Vec<u8> {
        vec![player_index, chunk_grid_width]
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let connect = Self {
            player_index: reader.u8()?,
            chunk_grid_width: reader.u8()?,
        };
        reader.finish()?;
        Ok(connect)
    }
}

/// `ConnectCoop` (8) reserves and then enters a player slot on an existing connection.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectCoop {
    Reserve {
        slot: u8,
        username: String,
        position: (f32, f32),
    },
    Enter(PlayerConnect),
}

impl ConnectCoop {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let stage = reader.u8()?;
        let slot = reader.u8()?;
        match stage {
            1 => {
                let reserve = Self::Reserve {
                    slot,
                    username: reader.utf()?,
                    position: (reader.f32()?, reader.f32()?),
                };
                reader.finish()?;
                Ok(reserve)
            }
            2 => {
                let connect = PlayerConnect::decode(reader.rest())?;
                if connect.player_index != slot {
                    return Err(DecodeError::CoopSlotMismatch);
                }
                Ok(Self::Enter(connect))
            }
            _ => Err(DecodeError::BadCoopStage(stage)),
        }
    }
}

/// `ConnectedCoop` (9): a grant or a denial with its reason string.
pub fn encode_connected_coop(slot: u8, denial: Option<&str>) -> Vec<u8> {
    let mut payload = vec![u8::from(denial.is_none()), slot];
    if let Some(reason) = denial {
        writer::put_utf(&mut payload, reason);
    }
    payload
}

#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub username: String,
    pub password: String,
    pub client_version: String,
    pub auth_type: i32,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, format: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        format
            .debug_struct("Login")
            .field("username", &self.username)
            .field("client_version", &self.client_version)
            .field("auth_type", &self.auth_type)
            .finish_non_exhaustive()
    }
}

impl Login {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        // LoginPacket.parse uses Java String.trim(), which stops above U+0020.
        fn login_field(reader: &mut Reader<'_>) -> Result<String, DecodeError> {
            let value = reader.utf()?;
            let trimmed = value.trim_matches(|c| c <= ' ');
            Ok(if trimmed.len() == value.len() { value } else { trimmed.to_owned() })
        }
        let mut reader = Reader::new(payload);
        let login = Self {
            username: login_field(&mut reader)?,
            password: login_field(&mut reader)?,
            client_version: login_field(&mut reader)?,
            auth_type: reader.i32()?,
        };
        reader.finish()?;
        Ok(login)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksumKind {
    Total,
    Group,
    Files,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checksum {
    pub kind: ChecksumKind,
    pub lua: Option<String>,
    pub script: Option<String>,
    pub animation: Option<String>,
}

impl Checksum {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let kind = match reader.i16()? {
            1 => ChecksumKind::Total,
            2 => ChecksumKind::Group,
            3 => ChecksumKind::Files,
            4 => ChecksumKind::Error,
            value => return Err(DecodeError::BadChecksumKind(value)),
        };
        let (lua, script, animation) = if kind == ChecksumKind::Total {
            (
                Some(reader.utf()?),
                Some(reader.utf()?),
                Some(reader.utf()?),
            )
        } else {
            (None, None, None)
        };
        Ok(Self {
            kind,
            lua,
            script,
            animation,
        })
    }

    pub fn encode_total_reply(lua: bool, script: bool, animation: bool) -> Vec<u8> {
        vec![0, 1, u8::from(lua), u8::from(script), u8::from(animation)]
    }
}

/// `RequestType` (`docs/request-data-payloads.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    /// The client asks for a payload; no body follows.
    Request = 1,
    FullData = 2,
    PartData = 3,
    PartDataAck = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestId {
    ConnectionDetails = 0,
    ZombieOutfitDescriptors = 1,
    PlayerZombieDescriptors = 2,
    RadioData = 3,
    WorldMap = 4,
    PlayerVisited = 5,
}

impl RequestId {
    pub fn from_byte(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::ConnectionDetails,
            1 => Self::ZombieOutfitDescriptors,
            2 => Self::PlayerZombieDescriptors,
            3 => Self::RadioData,
            4 => Self::WorldMap,
            5 => Self::PlayerVisited,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestData {
    pub kind: RequestKind,
    pub id: RequestId,
    pub data_size: Option<i32>,
    pub data_sent: Option<i32>,
    pub body: Vec<u8>,
}

impl RequestData {
    /// Stock RequestDataPacket.write only appends part lengths and data on
    /// the server. A client can echo the two enum bytes during loading.
    pub fn decode_client(payload: &[u8]) -> Result<Self, DecodeError> {
        if let [kind @ (3 | 4), id] = *payload {
            return Ok(Self {
                kind: if kind == 3 { RequestKind::PartData } else { RequestKind::PartDataAck },
                id: RequestId::from_byte(id).ok_or(DecodeError::BadRequestId(id))?,
                data_size: None,
                data_sent: None,
                body: Vec::new(),
            });
        }
        Self::decode(payload)
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let kind = match reader.u8()? {
            1 => RequestKind::Request,
            2 => RequestKind::FullData,
            3 => RequestKind::PartData,
            4 => RequestKind::PartDataAck,
            value => return Err(DecodeError::BadRequestKind(value)),
        };
        let raw_id = reader.u8()?;
        let id = RequestId::from_byte(raw_id).ok_or(DecodeError::BadRequestId(raw_id))?;
        let (data_size, data_sent, body) = match kind {
            RequestKind::PartData => {
                let data_size = reader.i32()?;
                let data_sent = reader.i32()?;
                let part_size = reader.i32()?.max(0) as usize;
                (
                    Some(data_size),
                    Some(data_sent),
                    reader.take(part_size)?.to_vec(),
                )
            }
            RequestKind::PartDataAck => (Some(reader.i32()?), Some(reader.i32()?), Vec::new()),
            RequestKind::Request => (None, None, Vec::new()),
            RequestKind::FullData => (None, None, reader.rest().to_vec()),
        };
        Ok(Self {
            kind,
            id,
            data_size,
            data_sent,
            body,
        })
    }

    pub fn encode_full(id: RequestId, body: &[u8]) -> Vec<u8> {
        let mut payload = vec![RequestKind::FullData as u8, id as u8];
        payload.extend_from_slice(body);
        payload
    }

    /// Part size used by the server. The documents do not give a threshold;
    /// this is a choice, not a protocol constant.
    pub const PART_SIZE: usize = 64 * 1024;

    /// Every `RequestData` payload needed to deliver `body`: one `FullData`
    /// when it fits in `part_size` bytes, otherwise `PartData` chunks of at
    /// most `part_size` bytes, in order. Each chunk carries `dataSize` (the
    /// whole body), `dataSent` (the offset of its first byte) and `partSize`;
    /// the sender is done when the last chunk's `dataSent + partSize` equals
    /// `dataSize`.
    pub fn encode_all(id: RequestId, body: &[u8], part_size: usize) -> Vec<Vec<u8>> {
        let part_size = part_size.max(1);
        if body.len() <= part_size {
            return vec![Self::encode_full(id, body)];
        }
        body.chunks(part_size)
            .enumerate()
            .map(|(index, part)| {
                Self::encode_part(id, body.len() as i32, (index * part_size) as i32, part)
            })
            .collect()
    }

    pub fn encode_part(id: RequestId, data_size: i32, data_sent: i32, body: &[u8]) -> Vec<u8> {
        let mut payload = vec![RequestKind::PartData as u8, id as u8];
        payload.extend_from_slice(&data_size.to_be_bytes());
        payload.extend_from_slice(&data_sent.to_be_bytes());
        payload.extend_from_slice(&(body.len() as i32).to_be_bytes());
        payload.extend_from_slice(body);
        payload
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionDetails {
    pub max_players: i32,
    pub player_index: u8,
    pub role_name: String,
    pub game_map: String,
    pub start: (i32, i32, i32),
}

impl ConnectionDetails {
    /// `ConnectionDetails` body for a no-mod, no-Steam, no-2FA server, written
    /// row by row from `docs/request-data-payloads.md`.
    pub fn encode_minimal(
        game_map: &str,
        start: (i32, i32, i32),
        world_dictionary: &[u8],
    ) -> Vec<u8> {
        Self::encode_with_public_options(game_map, start, world_dictionary, &[])
    }

    pub fn encode_with_public_options(
        game_map: &str,
        start: (i32, i32, i32),
        world_dictionary: &[u8],
        public_options: &[(&str, &str)],
    ) -> Vec<u8> {
        Self::encode_with_options(game_map, start, world_dictionary, public_options, &[])
    }

    pub fn encode_with_options(
        game_map: &str,
        start: (i32, i32, i32),
        world_dictionary: &[u8],
        public_options: &[(&str, &str)],
        sandbox_options: &[(&str, &str)],
    ) -> Vec<u8> {
        connection::ConnectionDetailsBody {
            reset_id: 0,
            max_players: 32,
            role_name: "Survivor".to_owned(),
            role_description: "Have no capabilities.".to_owned(),
            game_map: game_map.to_owned(),
            start,
            poisonous_berry: String::new(),
            poisonous_mushroom: String::new(),
            world_dictionary: world_dictionary.to_vec(),
        }
        .encode_with_options(public_options, sandbox_options)
    }

    pub fn decode(body: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(body);
        let _coop = reader.bool()?;
        let max_players = reader.i32()?;
        if reader.bool()? {
            reader.i64()?;
            reader.utf()?;
        }
        let player_index = reader.u8()?;
        let role_name = reader.utf()?;
        let _role_description = reader.utf()?;
        for _ in 0..4 {
            reader.f32()?;
        }
        reader.i32()?;
        let capabilities = reader.u8()?;
        reader.take(capabilities as usize)?;
        reader.bool()?;
        let game_map = reader.utf()?;
        // Rows 11-13: `i32 modCount`, then `UTF id`, `UTF workshopId`,
        // `UTF name` per mod. (Rows 9-10, workshop items, are Steam-only.)
        let mod_count = reader.i32()?;
        for _ in 0..mod_count.max(0) {
            reader.utf()?;
            reader.utf()?;
            reader.utf()?;
        }
        let start_x = reader.i32()?;
        let start_y = reader.i32()?;
        let start_z = reader.i32()?;
        Ok(Self {
            max_players,
            player_index,
            role_name,
            game_map,
            start: (start_x, start_y, start_z),
        })
    }
}

/// Spawn points per profession: `(profession, [(posX, posY, posZ)])`, in the
/// order the table is written.
pub type SpawnPoints = Vec<(String, Vec<(f64, f64, f64)>)>;

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnRegion {
    pub region: i32,
    pub name: String,
    /// Install-relative point file, or empty when points are embedded in the region.
    pub file: String,
    pub points: SpawnPoints,
}

impl SpawnRegion {
    /// `i32 index` then a `KahluaTable.save` body (`packet-spec.csv`, packet
    /// 117 `read`: `index = bb.getInt()`, `newReg.load(...)`).
    ///
    /// The table is `i32 count` followed by `i8 keyType, key, i8 valueType,
    /// value` per entry (`codec-spec.csv`, codec `KahluaTable`: key type 0 is a
    /// string and 1 a double; value type 0 is a string, 1 a double, 2 a table).
    /// The shape is the one in the reference capture (frames 28-79):
    ///
    /// ```text
    /// { name = <string>, file = <string>,
    ///   points = { <profession> = { [1] = { posX, posY, posZ }, [2] = ... }, ... } }
    /// ```
    ///
    /// Point lists are keyed by 1-based **doubles** and every coordinate is a
    /// double; that is how Lua numbers are written (`KahluaTable.save` has no
    /// integer type).
    pub fn encode(&self) -> Vec<u8> {
        let mut payload = self.region.to_be_bytes().to_vec();
        let has_file = !self.file.is_empty();
        payload.extend_from_slice(&(2 + i32::from(has_file)).to_be_bytes());
        write_lua_string_entry(&mut payload, "name", &self.name);
        if has_file {
            write_lua_string_entry(&mut payload, "file", &self.file);
        }
        payload.push(0);
        write_utf(&mut payload, "points");
        payload.push(LUA_TABLE);
        payload.extend_from_slice(&(self.points.len() as i32).to_be_bytes());
        for (profession, points) in &self.points {
            payload.push(0);
            write_utf(&mut payload, profession);
            payload.push(LUA_TABLE);
            payload.extend_from_slice(&(points.len() as i32).to_be_bytes());
            for (index, (x, y, z)) in points.iter().enumerate() {
                payload.push(LUA_DOUBLE);
                payload.extend_from_slice(&((index + 1) as f64).to_be_bytes());
                payload.push(LUA_TABLE);
                payload.extend_from_slice(&3i32.to_be_bytes());
                write_lua_number_entry(&mut payload, "posX", *x);
                write_lua_number_entry(&mut payload, "posY", *y);
                write_lua_number_entry(&mut payload, "posZ", *z);
            }
        }
        payload
    }
}

/// `KahluaTable.save` type bytes shared by keys and values.
const LUA_DOUBLE: u8 = 1;
const LUA_TABLE: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    UnexpectedEnd,
    TrailingBytes(usize),
    BadMarker(Option<u8>),
    UnknownPacket(u16),
    BadChecksumKind(i16),
    BadRequestKind(u8),
    BadRequestId(u8),
    StringTooLong(i16),
    BadContainerType(u8),
    BadTransactionState(u8),
    BadCoopStage(u8),
    CoopSlotMismatch,
    BadEntityRequest(&'static str),
    /// An item or item list that cannot be read: what, as a short phrase.
    BadItem(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for DecodeError {}

pub struct Reader<'a> {
    bytes: &'a [u8],
    cursor: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, cursor: 0 }
    }

    pub fn take(&mut self, count: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .cursor
            .checked_add(count)
            .ok_or(DecodeError::UnexpectedEnd)?;
        let slice = self
            .bytes
            .get(self.cursor..end)
            .ok_or(DecodeError::UnexpectedEnd)?;
        self.cursor = end;
        Ok(slice)
    }

    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    pub fn bool(&mut self) -> Result<bool, DecodeError> {
        Ok(self.u8()? != 0)
    }

    pub fn i16(&mut self) -> Result<i16, DecodeError> {
        Ok(i16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub fn f64(&mut self) -> Result<f64, DecodeError> {
        Ok(f64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub fn consumed(&self) -> usize {
        self.cursor
    }

    pub fn f32(&mut self) -> Result<f32, DecodeError> {
        Ok(f32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn utf(&mut self) -> Result<String, DecodeError> {
        let length = self.i16()?;
        if length < 0 {
            return Err(DecodeError::StringTooLong(length));
        }
        Ok(String::from_utf8_lossy(self.take(length as usize)?).into_owned())
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len() - self.cursor
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let rest = &self.bytes[self.cursor..];
        self.cursor = self.bytes.len();
        rest
    }

    pub fn finish(&self) -> Result<(), DecodeError> {
        if self.cursor == self.bytes.len() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes(self.bytes.len() - self.cursor))
        }
    }
}

/// One `KahluaTable` entry whose key and value are both strings (type `0`).
fn write_lua_number_entry(output: &mut Vec<u8>, key: &str, value: f64) {
    output.push(0);
    write_utf(output, key);
    output.push(LUA_DOUBLE);
    output.extend_from_slice(&value.to_be_bytes());
}

fn write_lua_string_entry(output: &mut Vec<u8>, key: &str, value: &str) {
    output.push(0);
    write_utf(output, key);
    output.push(0);
    write_utf(output, value);
}

pub(crate) fn write_utf(output: &mut Vec<u8>, value: &str) {
    output.extend_from_slice(&(value.len() as i16).to_be_bytes());
    output.extend_from_slice(value.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_trims_only_java_ascii_padding() {
        let mut payload = Vec::new();
        for field in ["\tTest User\r", " verifier ", "\n42.23.0\u{a0} "] {
            write_utf(&mut payload, field);
        }
        payload.extend(1_i32.to_be_bytes());
        let login = Login::decode(&payload).unwrap();
        assert_eq!(login.username, "Test User");
        assert_eq!(login.password, "verifier");
        assert_eq!(login.client_version, "42.23.0\u{a0}");
    }

    #[test]
    fn decodes_synthetic_login() {
        let datagram = b"\x86\x00\x01\x00\x03Ada\x00\x07fixture\x00\x0742.22.2\x00\x00\x00\x01";
        let packet = AppPacket::decode(datagram).unwrap();
        assert_eq!(packet.kind, PacketType::Login);
        let login = Login::decode(packet.payload).unwrap();
        assert_eq!(login.username, "Ada");
        assert_eq!(login.password, "fixture");
        assert_eq!(login.client_version, "42.22.2");
        assert_eq!(login.auth_type, 1);
    }

    #[test]
    fn decodes_captured_request_data() {
        // Stock frame 204. This is a PartData echo, not a transfer acknowledgement.
        let echo = RequestData::decode_client(&[3, 0]).unwrap();
        assert_eq!(echo.kind, RequestKind::PartData);
        assert_eq!(echo.id, RequestId::ConnectionDetails);
        assert!(RequestData::decode(&[3, 0]).is_err());
        assert_eq!(RequestData::decode_client(&[4, 0]).unwrap().kind, RequestKind::PartDataAck);
        assert!(RequestData::decode_client(&[3, 255]).is_err());
        let datagram = hex("86002b0400000000000000000000");
        let packet = AppPacket::decode(&datagram).unwrap();
        assert_eq!(packet.kind, PacketType::RequestData);
        let request = RequestData::decode(packet.payload).unwrap();
        assert_eq!(request.kind, RequestKind::PartDataAck);
        assert_eq!(request.id, RequestId::ConnectionDetails);
    }

    #[test]
    fn encodes_checksum_reply() {
        assert_eq!(
            Checksum::encode_total_reply(true, true, true),
            vec![0, 1, 1, 1, 1]
        );
    }

    fn lua_string(bytes: &[u8], at: &mut usize) -> String {
        let length = i16::from_be_bytes([bytes[*at], bytes[*at + 1]]) as usize;
        let value = String::from_utf8(bytes[*at + 2..*at + 2 + length].to_vec()).unwrap();
        *at += 2 + length;
        value
    }

    fn lua_double(bytes: &[u8], at: &mut usize) -> f64 {
        let value = f64::from_be_bytes(bytes[*at..*at + 8].try_into().unwrap());
        *at += 8;
        value
    }

    fn lua_count(bytes: &[u8], at: &mut usize) -> i32 {
        let value = i32::from_be_bytes(bytes[*at..*at + 4].try_into().unwrap());
        *at += 4;
        value
    }

    #[test]
    fn encodes_spawn_region_with_a_points_table() {
        let region = SpawnRegion {
            region: 1,
            name: "Muldraugh, KY".to_owned(),
            file: "media/maps/Muldraugh, KY/spawnpoints.lua".to_owned(),
            points: vec![
                ("chef".to_owned(), vec![(10_770.0, 10_271.0, 0.0)]),
                (
                    "unemployed".to_owned(),
                    vec![(10_637.0, 10_267.0, 0.0), (10_720.0, 10_195.0, 0.0)],
                ),
            ],
        };
        let payload = region.encode();
        assert_eq!(&payload[..4], &[0, 0, 0, 1], "region index");
        let mut at = 4;
        assert_eq!(lua_count(&payload, &mut at), 3, "name, file, points");
        for expected in ["name", "file"] {
            assert_eq!(payload[at], 0, "key type: string");
            at += 1;
            assert_eq!(lua_string(&payload, &mut at), expected);
            assert_eq!(payload[at], 0, "value type: string");
            at += 1;
            lua_string(&payload, &mut at);
        }
        assert_eq!(payload[at], 0);
        at += 1;
        assert_eq!(lua_string(&payload, &mut at), "points");
        assert_eq!(payload[at], 2, "value type: table");
        at += 1;
        assert_eq!(lua_count(&payload, &mut at), 2, "professions");
        let mut seen = Vec::new();
        for _ in 0..2 {
            assert_eq!(payload[at], 0, "profession key is a string");
            at += 1;
            let profession = lua_string(&payload, &mut at);
            assert_eq!(payload[at], 2, "profession value is a table");
            at += 1;
            let count = lua_count(&payload, &mut at);
            for index in 1..=count {
                assert_eq!(payload[at], 1, "point key is a double");
                at += 1;
                assert_eq!(lua_double(&payload, &mut at), f64::from(index));
                assert_eq!(payload[at], 2, "point is a table");
                at += 1;
                assert_eq!(lua_count(&payload, &mut at), 3);
                for key in ["posX", "posY", "posZ"] {
                    assert_eq!(payload[at], 0);
                    at += 1;
                    assert_eq!(lua_string(&payload, &mut at), key);
                    assert_eq!(payload[at], 1, "coordinate is a double");
                    at += 1;
                    seen.push((key, lua_double(&payload, &mut at)));
                }
            }
            let _ = profession;
        }
        assert_eq!(at, payload.len(), "no trailing bytes");
        assert_eq!(seen[0], ("posX", 10_770.0));
        assert_eq!(seen[7], ("posY", 10_195.0));
    }

    #[test]
    fn decodes_a_client_create_player() {
        let descriptor = default_survivor_desc("Angelica", "Green");
        let mut payload = vec![0u8];
        write_utf(&mut payload, "Muldraugh, KY");
        payload.extend_from_slice(&descriptor);
        payload.extend_from_slice(&[0xaa; 48]);
        let request = CreatePlayerRequest::decode(&payload).unwrap();
        assert_eq!(request.player_index, 0);
        assert_eq!(request.spawn_region_name, "Muldraugh, KY");
        assert_eq!(request.descriptor, descriptor);
    }

    #[test]
    fn server_create_player_is_index_then_character() {
        let character =
            PlayerCharacter::new((1.0, 2.0, 0.0), "Ada", default_survivor_desc("A", "B"));
        let payload = CreatePlayer::encode(3, &character);
        assert_eq!(payload[0], 3);
        assert_eq!(&payload[1..], &character.encode()[..]);
    }

    #[test]
    fn encodes_connection_immediate() {
        assert_eq!(QueueMessage::encode_connection_immediate(), vec![1]);
        assert_eq!(
            QueueMessage::from_byte(1),
            Some(QueueMessage::ConnectionImmediate)
        );
    }

    #[test]
    fn small_bodies_are_one_full_data_packet() {
        let packets = RequestData::encode_all(RequestId::RadioData, &[1, 2, 3], 16);
        assert_eq!(packets, vec![vec![2, 3, 1, 2, 3]]);
    }

    #[test]
    fn large_bodies_are_chunked_with_running_offsets() {
        let body: Vec<u8> = (0..10).collect();
        let packets = RequestData::encode_all(RequestId::WorldMap, &body, 4);
        assert_eq!(packets.len(), 3);
        let mut rebuilt = Vec::new();
        for (index, packet) in packets.iter().enumerate() {
            let decoded = RequestData::decode(packet).unwrap();
            assert_eq!(decoded.kind, RequestKind::PartData);
            assert_eq!(decoded.data_size, Some(10));
            assert_eq!(decoded.data_sent, Some((index * 4) as i32));
            rebuilt.extend_from_slice(&decoded.body);
        }
        assert_eq!(rebuilt, body);
    }

    #[test]
    fn connection_details_round_trips_through_the_decoder() {
        let body = ConnectionDetails::encode_minimal(
            "Muldraugh, KY",
            (10_745, 9_412, 0),
            &world_dictionary::frame_blob(&[]),
        );
        let details = ConnectionDetails::decode(&body).unwrap();
        assert_eq!(details.max_players, 32);
        assert_eq!(details.game_map, "Muldraugh, KY");
        assert_eq!(details.start, (10_745, 9_412, 0));
    }

    #[test]
    fn connection_details_ends_with_the_dictionary_sentinel() {
        let body = ConnectionDetails::encode_minimal(
            "Muldraugh, KY",
            (0, 0, 0),
            &world_dictionary::frame_blob(&[]),
        );
        let sentinel = b"DICTIONARY_PACKET_END";
        assert!(body.ends_with(sentinel));
        // i32 blobLength counts everything after itself: blob (empty) + the
        // sentinel's i16 length prefix and bytes.
        let length_at = body.len() - sentinel.len() - 2 - 4;
        assert_eq!(
            &body[length_at..length_at + 4],
            &((sentinel.len() + 2) as i32).to_be_bytes()
        );
    }

    #[test]
    fn stock_4223_vehicle_corpse_and_object_state_delivery_modes() {
        use super::Reliability::{Reliable, ReliableOrdered};
        for (id, kind, priority) in [
            (29, PacketType::ForageItemFound, 1),
            (54, PacketType::SlowFactor, 1),
            (84, PacketType::VehicleSoundAddVehicle, 2),
            (85, PacketType::VehicleSoundRemoveVehicle, 2),
            (86, PacketType::VehicleSoundUpdateVehicle, 2),
            (92, PacketType::BurnCorpse, 2),
            (97, PacketType::EatBody, 1),
            (206, PacketType::SendCustomColor, 2),
            (299, PacketType::DebugStory, 2),
            (207, PacketType::SyncCompost, 1),
            (213, PacketType::ChangeTextColor, 1),
            (197, PacketType::SyncIsoObject, 1),
            (215, PacketType::ChunkObjectStateResponse, 1),
            (216, PacketType::ChunkObjectStateRequest, 1),
        ] {
            assert_eq!(PacketType::from_id(id), Some(kind));
            assert_eq!(kind.id(), id);
            assert_eq!(kind.reliability(), Reliable);
            assert_eq!(kind.send_priority(), priority);
        }
        assert_eq!(PacketType::from_id(174), Some(PacketType::PlayerEmptyShot));
        assert_eq!(PacketType::PlayerEmptyShot.id(), 174);
        assert_eq!(PacketType::PlayerEmptyShot.reliability(), super::Reliability::Unreliable);
        assert_eq!(PacketType::PlayerEmptyShot.send_priority(), 2);
        assert_eq!(PacketType::GameEntity.reliability(), ReliableOrdered);
        assert_eq!(PacketType::GameEntity.send_priority(), 1);
    }

    #[test]
    fn server_ping_echoes_the_endpoint_and_counts_the_query_connection() {
        let query = b"\0\x09127.0.0.1";
        assert_eq!(PacketType::Ping.id(), 116);
        assert_eq!(PacketType::from_id(116), Some(PacketType::Ping));
        assert_eq!(PacketType::Ping.reliability(), super::Reliability::Unreliable);
        assert_eq!(PacketType::Ping.send_priority(), 0);
        assert_eq!(PacketType::Ping.ordering_channel(), 0);
        assert_eq!(super::ping_reply(query, 2, 32).unwrap(),
            b"\0\x09127.0.0.1\0\0\0\x02\0\0\0\x20");
        assert!(super::ping_reply(&query[..10], 1, 32).is_err());
        assert!(super::ping_reply(b"\xff\xff", 1, 32).is_err());
    }

    #[test]
    fn the_catalogs_unreliable_packets_are_marked_unreliable_and_the_rest_keep_their_mode() {
        use super::Reliability::*;
        assert_eq!(PacketType::WorldMapPlayerPosition.reliability(), UnreliableSequenced);
        assert_eq!(PacketType::ZombieList.reliability(), Unreliable);
        assert_eq!(
            PacketType::ZombieSimulationUnreliable.reliability(),
            Unreliable
        );
        assert_eq!(
            PacketType::ZombieSynchronizationUnreliable.reliability(),
            Unreliable
        );
        // `RELIABLE` (2) in the catalog: the reliable twins and the id lists.
        assert_eq!(
            PacketType::ZombieSynchronizationReliable.reliability(),
            Reliable
        );
        assert_eq!(PacketType::ZombieRequest.reliability(), Reliable);
        assert_eq!(PacketType::ZombieDeleteOnClient.reliability(), Reliable);
        // `RELIABLE_ORDERED` (3).
        assert_eq!(PacketType::ItemTransaction.reliability(), ReliableOrdered);
        assert_eq!(PacketType::NetTimedAction.reliability(), ReliableOrdered);
    }

    #[test]
    fn sandbox_block_has_one_trailing_preset_and_no_option_rows() {
        let body = ConnectionDetails::encode_minimal(
            "Muldraugh, KY",
            (0, 0, 0),
            &world_dictionary::frame_blob(&[]),
        );
        let at = body
            .windows(4)
            .position(|window| window == b"SAND")
            .expect("SAND magic");
        assert_eq!(&body[at + 4..at + 8], &253i32.to_be_bytes());
        assert_eq!(&body[at + 8..at + 12], &6i32.to_be_bytes());
        assert_eq!(&body[at + 12..at + 16], &0i32.to_be_bytes(), "option count");
        assert_eq!(&body[at + 16..at + 18], &0i16.to_be_bytes(), "empty preset");
    }

    #[test]
    fn role_packets_match_42_23_ordinals_and_reliable_ordering() {
        for (id, kind) in [(222, PacketType::Cheats), (303, PacketType::ExtraInfo),
            (304, PacketType::PlayerRole), (305, PacketType::DebugRemoveItem)] {
            assert_eq!(kind.id(), id);
            assert_eq!(PacketType::from_id(id), Some(kind));
            assert_eq!(kind.reliability(), Reliability::ReliableOrdered);
        }
        assert_eq!(PacketType::from_id(306), None);
    }

    #[test]
    fn stock_4223_coop_new_and_saved_player_handshake() {
        // 20261218-045909-stock-4223-coopjoin, frames 3096/3098/3108,
        // repeated by the saved player at 9623/9624/9631. Denial at 3861.
        let reserve = hex("010100086c6f63616c74776f462656004613da00");
        assert_eq!(
            ConnectCoop::decode(&reserve).unwrap(),
            ConnectCoop::Reserve {
                slot: 1,
                username: "localtwo".into(),
                position: (10645.5, 9462.5),
            }
        );
        assert_eq!(encode_connected_coop(1, None), [1, 1]);
        assert_eq!(
            ConnectCoop::decode(&[2, 1, 1, 13]).unwrap(),
            ConnectCoop::Enter(PlayerConnect { player_index: 1, chunk_grid_width: 13 })
        );
        assert!(ConnectCoop::decode(&[2, 1, 1, 13, 0]).is_err());
        assert_eq!(
            encode_connected_coop(1, Some("Coop players not allowed")),
            b"\x00\x01\x00\x18Coop players not allowed"
        );
    }

    #[test]
    fn encodes_player_connect() {
        // Stock 42.23.0, 20261217-210030-stock-4223-join, frame 684.
        assert_eq!(PlayerConnect::encode(0, 13), [0, 13]);
        assert_eq!(PlayerConnect::encode(0, 7), vec![0, 7]);
        let connect = PlayerConnect::decode(&[1, 19]).unwrap();
        assert_eq!(connect.player_index, 1);
        assert_eq!(connect.chunk_grid_width, 19);
        assert_eq!(ConnectCoop::decode(&[2, 1, 1, 19]).unwrap(), ConnectCoop::Enter(connect));
        assert!(PlayerConnect::decode(&[0, 7, 0]).is_err());
        assert!(ConnectCoop::decode(&[2, 0, 1, 19]).is_err());
    }

    fn hex(value: &str) -> Vec<u8> {
        (0..value.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
            .collect()
    }
}
