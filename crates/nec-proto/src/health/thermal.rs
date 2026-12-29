use crate::player::BODY_PART_COUNT;
use crate::writer::{put_f32, put_i32};
use crate::{DecodeError, Reader};

pub const CORE: usize = 6; // BodyPartType.Torso_Upper
pub const STEP_MS: u16 = 100;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThermalNode {
    pub temperature: f32,
    pub skin: f32,
    pub heat_delta: f32,
    pub primary: f32,
    pub secondary: f32,
    pub insulation: f32,
    pub wind_resistance: f32,
    pub body_wetness: f32,
    pub clothing_wetness: f32,
}

impl Default for ThermalNode {
    fn default() -> Self {
        Self {
            temperature: 37.0,
            skin: 33.0,
            heat_delta: 0.0,
            primary: 0.0,
            secondary: 0.0,
            insulation: 0.0,
            wind_resistance: 0.0,
            body_wetness: 0.0,
            clothing_wetness: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThermalState {
    pub setpoint: f32,
    pub metabolic_rate: f32,
    pub metabolic_rate_real: f32,
    pub metabolic_target: f32,
    pub body_heat_delta: f32,
    pub core_heat_delta: f32,
    pub damage: f32,
    pub damage_counter: f32,
    pub damage_duration: f32,
    pub nodes: [ThermalNode; BODY_PART_COUNT],
    /// These samples and the fractional simulation step are internal continuity.
    pub core_sample: f32,
    pub core_change: f32,
    pub core_change_counter: f32,
    pub remainder_ms: u16,
}

impl Default for ThermalState {
    fn default() -> Self {
        Self {
            setpoint: 37.0,
            metabolic_rate: 1.5,
            metabolic_rate_real: 1.5,
            metabolic_target: 1.5,
            body_heat_delta: 0.0,
            core_heat_delta: 0.0,
            damage: 0.0,
            damage_counter: 0.0,
            damage_duration: 0.0,
            nodes: [ThermalNode::default(); BODY_PART_COUNT],
            core_sample: 37.0,
            core_change: 0.0,
            core_change_counter: 0.0,
            remainder_ms: 0,
        }
    }
}

impl ThermalState {
    pub fn from_legacy(temperature: f32, parts: &[super::BodyPart; BODY_PART_COUNT]) -> Self {
        let mut thermal = Self::default();
        if temperature.is_finite() && (20.0..=40.0).contains(&temperature) {
            thermal.nodes[CORE].temperature = temperature;
            thermal.core_sample = temperature;
        }
        for (node, part) in thermal.nodes.iter_mut().zip(parts) {
            if part.wetness.is_finite() {
                node.body_wetness = (part.wetness * 0.01).clamp(0.0, 1.0);
            }
        }
        thermal
    }

    /// Stock version 251 `Thermoregulator.save` without the caller's presence byte.
    pub fn write_stock(&self, out: &mut Vec<u8>) {
        for value in [
            self.setpoint,
            self.metabolic_rate,
            self.metabolic_rate_real,
            self.metabolic_target,
            self.body_heat_delta,
            self.core_heat_delta,
            self.damage,
            self.damage_counter,
            self.damage_duration,
        ] {
            put_f32(out, value);
        }
        put_i32(out, BODY_PART_COUNT as i32);
        for (index, node) in self.nodes.iter().enumerate() {
            put_i32(out, index as i32);
            for value in [
                node.temperature,
                node.skin,
                node.heat_delta,
                node.primary,
                node.secondary,
                node.insulation,
                node.wind_resistance,
                node.body_wetness,
                node.clothing_wetness,
            ] {
                put_f32(out, value);
            }
        }
    }

    pub(super) fn write_saved(&self, out: &mut Vec<u8>) {
        self.write_stock(out);
        for value in [self.core_sample, self.core_change, self.core_change_counter] {
            put_f32(out, value);
        }
        out.extend(self.remainder_ms.to_be_bytes());
    }

    pub(super) fn read_saved(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let [setpoint, metabolic_rate, metabolic_rate_real, metabolic_target, body_heat_delta, core_heat_delta, damage, damage_counter, damage_duration] =
            read_floats(reader)?;
        if reader.i32()? != BODY_PART_COUNT as i32 {
            return Err(DecodeError::BadItem("invalid thermal node count"));
        }
        let mut nodes = [ThermalNode::default(); BODY_PART_COUNT];
        for (index, node) in nodes.iter_mut().enumerate() {
            if reader.i32()? != index as i32 {
                return Err(DecodeError::BadItem("invalid thermal node identity"));
            }
            let [temperature, skin, heat_delta, primary, secondary, insulation, wind_resistance, body_wetness, clothing_wetness] =
                read_floats(reader)?;
            *node = ThermalNode {
                temperature,
                skin,
                heat_delta,
                primary,
                secondary,
                insulation,
                wind_resistance,
                body_wetness,
                clothing_wetness,
            };
        }
        let [core_sample, core_change, core_change_counter] = read_floats(reader)?;
        let remainder_ms = reader.i16()? as u16;
        if remainder_ms >= STEP_MS {
            return Err(DecodeError::BadItem("invalid thermal step remainder"));
        }
        Ok(Self {
            setpoint,
            metabolic_rate,
            metabolic_rate_real,
            metabolic_target,
            body_heat_delta,
            core_heat_delta,
            damage,
            damage_counter,
            damage_duration,
            nodes,
            core_sample,
            core_change,
            core_change_counter,
            remainder_ms,
        })
    }
}

fn read_floats<const N: usize>(reader: &mut Reader<'_>) -> Result<[f32; N], DecodeError> {
    let mut values = [0.0; N];
    for value in &mut values {
        *value = reader.f32()?;
        if !value.is_finite() {
            return Err(DecodeError::BadItem("invalid thermal value"));
        }
    }
    Ok(values)
}

/// Stock owner-only `ClothingWetness` body. Larger changes can be split into packets.
pub fn clothing_wetness(player: i16, items: &[(i32, f32)]) -> Vec<u8> {
    assert!(items.len() <= usize::from(u8::MAX));
    let mut out = player.to_be_bytes().to_vec();
    out.push(items.len() as u8);
    for &(item, wetness) in items {
        put_i32(&mut out, item);
        put_f32(&mut out, wetness);
    }
    out
}
