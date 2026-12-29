use super::{ContainerId, DecodeError, ObjectRef, Reader};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthAction {
    Bandage,
    Stitch,
    Splint,
    Disinfect,
    RemoveGlass,
    RemoveBullet,
    CleanBurn,
    Plantain,
    Comfrey,
    Garlic,
    CleanBandage,
    Eat,
    Drink,
    Pills,
}

impl HealthAction {
    pub(super) fn for_kind(kind: &str) -> Option<Self> {
        Some(match kind {
            "ISApplyBandage" => Self::Bandage,
            "ISStitch" => Self::Stitch,
            "ISSplint" => Self::Splint,
            "ISDisinfect" => Self::Disinfect,
            "ISRemoveGlass" => Self::RemoveGlass,
            "ISRemoveBullet" => Self::RemoveBullet,
            "ISCleanBurn" => Self::CleanBurn,
            "ISPlantainCataplasm" => Self::Plantain,
            "ISComfreyCataplasm" => Self::Comfrey,
            "ISGarlicCataplasm" => Self::Garlic,
            "ISCleanBandage" => Self::CleanBandage,
            "ISEatFoodAction" => Self::Eat,
            "ISDrinkFluidAction" => Self::Drink,
            "ISTakePillAction" => Self::Pills,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerRef {
    pub id: i16,
    pub slot: i8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRef {
    pub container: ContainerId,
    pub id: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HealthArgs {
    pub action: HealthAction,
    pub actor: Option<PlayerRef>,
    pub patient: Option<PlayerRef>,
    pub part: Option<(PlayerRef, u8)>,
    pub item: Option<ItemRef>,
    pub sheet: Option<ItemRef>,
    pub water: Option<ObjectRef>,
    pub recipe: Option<String>,
    pub apply: Option<bool>,
    pub hand_pain: bool,
    pub percentage: Option<f32>,
}

impl HealthArgs {
    pub(super) fn read(action: HealthAction, bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let mut args = Self {
            action,
            actor: None,
            patient: None,
            part: None,
            item: None,
            sheet: None,
            water: None,
            recipe: None,
            apply: None,
            hand_pain: false,
            percentage: None,
        };
        let count = reader.i32()?;
        if !(0..=32).contains(&count) {
            return Err(DecodeError::BadItem(
                "invalid number of health action arguments",
            ));
        }
        let mut seen = Vec::with_capacity(count as usize);
        for _ in 0..count {
            if reader.u8()? != 1 {
                return Err(DecodeError::BadItem("invalid health action argument key"));
            }
            let key = reader.utf()?;
            if seen.contains(&key) {
                return Err(DecodeError::BadItem("duplicate health action argument"));
            }
            match (key.as_str(), reader.u8()?) {
                ("character", 8) => args.actor = Some(read_player(&mut reader)?),
                ("otherPlayer", 8) => args.patient = Some(read_player(&mut reader)?),
                ("bodyPart", 10) => {
                    let owner = read_player(&mut reader)?;
                    let part = reader.i32()?;
                    if !(0..17).contains(&part) {
                        return Err(DecodeError::BadItem("invalid body part"));
                    }
                    args.part = Some((owner, part as u8));
                }
                ("item" | "plank" | "alcohol" | "bandage", 6) => {
                    args.item = Some(read_item(&mut reader)?);
                }
                ("rippedSheet", 6) => args.sheet = Some(read_item(&mut reader)?),
                ("waterObject" | "openFlame", 7) => {
                    if reader.u8()? != 1 {
                        return Err(DecodeError::BadItem("invalid health action object reference"));
                    }
                    let object = ObjectRef {
                        index: reader.i16()?,
                        x: reader.i32()?,
                        y: reader.i32()?,
                        z: reader.u8()? as i8,
                    };
                    if key == "waterObject" {
                        args.water = Some(object);
                    }
                    // The server checks smoking ignition against its own world state.
                }
                ("recipe", 14 | 25) => args.recipe = Some(reader.utf()?),
                ("doIt", 5) => args.apply = Some(reader.bool()?),
                ("handPain", 5) => args.hand_pain = reader.bool()?,
                ("percentage", 2) => args.percentage = Some(reader.f64()? as f32),
                ("percentage", 28) => args.percentage = Some(reader.f32()?),
                (_, 27 | 255) => {}
                (_, 0) => {
                    reader.i32()?;
                }
                (_, 1) => {
                    reader.utf()?;
                }
                (_, 2) => {
                    reader.f64()?;
                }
                (_, 5 | 31) => {
                    reader.u8()?;
                }
                (_, 28) => {
                    reader.f32()?;
                }
                (_, 29) => {
                    reader.i64()?;
                }
                (_, 30) => {
                    reader.i16()?;
                }
                _ => return Err(DecodeError::BadItem("unsupported health action argument")),
            }
            seen.push(key);
        }
        reader.finish()?;
        Ok(args)
    }
}

fn read_player(reader: &mut Reader<'_>) -> Result<PlayerRef, DecodeError> {
    Ok(PlayerRef {
        id: reader.i16()?,
        slot: reader.u8()? as i8,
    })
}

fn read_item(reader: &mut Reader<'_>) -> Result<ItemRef, DecodeError> {
    Ok(ItemRef {
        container: ContainerId::read(reader)?,
        id: reader.i32()?,
    })
}
