use super::{Key, StoreWrite};

pub(super) const PREFIX: &str = "m6:food_appliance_power:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ApplianceSite {
    pub(super) at: [i32; 3],
    pub(super) object: i16,
    pub(super) slot: i16,
    pub(super) sprite: i32,
}

impl ApplianceSite {
    pub(super) fn decode(name: &str) -> Option<Self> {
        let mut fields = name.strip_prefix(PREFIX)?.split(':');
        let x = fields.next()?.parse().ok()?;
        let y = fields.next()?.parse().ok()?;
        let z = fields.next()?.parse().ok()?;
        let site = Self {
            at: [x, y, z],
            object: fields.next()?.parse().ok()?,
            slot: fields.next()?.parse().ok()?,
            sprite: fields.next()?.parse().ok()?,
        };
        fields.next().is_none().then_some(site)
    }

    pub(super) fn key(self) -> Key {
        let [x, y, z] = self.at;
        Key::Meta(format!(
            "{PREFIX}{x}:{y}:{z}:{}:{}:{}",
            self.object, self.slot, self.sprite
        ))
    }
}

/// A continuous generator-only supply interval at one actual appliance slot.
/// The provider can change without a revision when coverage remains active.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct GeneratorProof {
    pub(super) powered: bool,
    pub(super) unplugged: bool,
    revision: u64,
    steady_outage_epoch: Option<u64>,
}

impl GeneratorProof {
    pub(super) fn first(powered: bool) -> Self {
        Self {
            powered,
            ..Self::default()
        }
    }

    pub(super) fn transition(self, powered: bool) -> Option<Self> {
        self.switch(powered, false)
    }

    pub(super) fn switch(self, powered: bool, unplugged: bool) -> Option<Self> {
        (self.powered != powered || self.unplugged != unplugged).then_some(())?;
        Some(Self {
            powered,
            unplugged,
            revision: self.revision.checked_add(1)?,
            steady_outage_epoch: None,
        })
    }

    /// `self` is the inactive proof opened by an observed last-source stop.
    pub(super) fn with_steady_outage(mut self, epoch: u64) -> Self {
        debug_assert!(!self.powered);
        self.steady_outage_epoch = Some(epoch);
        self
    }

    pub(super) fn encode(self) -> Vec<u8> {
        let mut bytes = vec![if self.unplugged { 2 } else { u8::from(self.powered) }];
        bytes.extend(self.revision.to_be_bytes());
        if let Some(epoch) = self.steady_outage_epoch {
            bytes.extend(epoch.to_be_bytes());
        }
        bytes
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        let (&tag, fields) = bytes.split_first()?;
        let (revision, outage) = fields.split_at_checked(8)?;
        let powered = match tag {
            0 | 2 => false,
            1 => true,
            _ => return None,
        };
        Some(Self {
            powered,
            unplugged: tag == 2,
            revision: u64::from_be_bytes(revision.try_into().ok()?),
            steady_outage_epoch: match outage {
                [] => None,
                _ if !powered => Some(u64::from_be_bytes(outage.try_into().ok()?)),
                _ => return None,
            },
        })
    }

    pub(super) fn write(self, site: ApplianceSite) -> StoreWrite {
        StoreWrite::put(site.key(), self.encode())
    }
}
