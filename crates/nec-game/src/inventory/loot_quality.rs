use super::{item_build, ItemCatalog, ItemRecord};
use crate::loot::{Distribution, Rng};

impl ItemCatalog {
    /// ItemPickerJava applies these rolls only to freshly drawn loot. Use an
    /// independent stream so item quality cannot perturb the next table roll.
    pub(super) fn loot_quality(
        &self,
        mut item: ItemRecord,
        seed: u64,
        dist: &Distribution,
        shop: bool,
        nested: bool,
    ) -> ItemRecord {
        let Some(info) = self.info(item.registry_id()) else {
            return item;
        };
        let s = &info.script;
        let mut rng = Rng::new(seed ^ (item.id() as u32 as u64) ^ 0x9a71_d505_d634_8f23);
        let tag = |name| s.tags.iter().any(|t| t == name);
        let weapon = s.kind == "weapon";
        let shown = tag("base:showcondition");
        let general = !shop && !dist.is_trash;
        if s.kind == "drainable" {
            let less = tag("base:lessfull");
            let max = item_build::full_uses(s.use_delta) as u32;
            let mut uses = None;
            // LESS_FULL gets the ordinary 40% chance if the first 80% fails.
            let random =
                (general || nested) && ((less && rng.below(100) < 80) || rng.below(100) < 40);
            for chance in [
                random.then_some(0),
                dist.is_trash.then_some(90),
                dist.is_worn.then_some(75),
            ]
            .into_iter()
            .flatten()
            {
                if chance > 0 && rng.below(100) < chance {
                    uses = Some(1);
                } else if max > 1 {
                    let first = rng.below(max);
                    uses = Some(
                        1 + if less {
                            first.min(rng.below(max))
                        } else {
                            first
                        },
                    );
                }
            }
            if let Some(changed) = uses.and_then(|n| self.with_item_uses(&item, n as i32)) {
                item = changed;
            }
        }
        let head = s.head_condition.is_some();
        let sharp = s.sharpness.is_some();
        let max = u32::from(s.condition_max.max(1));
        let ordinary = general && (shown || weapon || sharp) && (nested || rng.below(100) < 40);
        if !ordinary && !dist.is_trash && !dist.is_worn {
            return item;
        }
        let mut condition = None;
        if ordinary {
            // InventoryItem.randomizeHeadCondition actually writes *condition*.
            if !weapon || s.weapon.physics_object.is_some() || head {
                condition = Some(rng.below(max + 1).max(1));
            }
        }
        if shown || (weapon && s.weapon.physics_object.is_none()) {
            if dist.is_trash {
                condition = Some(1);
            }
            if dist.is_worn {
                condition = Some(if rng.below(100) < 25 {
                    1
                } else {
                    1 + rng.below(max).min(rng.below(max)).min(rng.below(max))
                });
            }
        }
        if let Some(c) = condition {
            item.set_condition(c as u8);
        }
        if weapon && (head || sharp) {
            let Some(mut attrs) = item.weapon_attributes() else {
                return item;
            };
            let mut ratio = condition.unwrap_or(max) as f32 / max as f32;
            if let Some((_, v)) = attrs.iter_mut().find(|(k, _)| *k == 1) {
                let cap = s.head_condition_max.unwrap_or(max as i32).max(1);
                if dist.is_worn || dist.is_trash {
                    let n = if dist.is_worn || rng.below(2) == 0 {
                        1 + rng.below((cap - 1) as u32) as i32
                    } else {
                        1
                    };
                    *v = n.to_be_bytes();
                }
                ratio = (i32::from_be_bytes(*v) as f32 / cap as f32).clamp(0., 1.);
            }
            if let Some((_, v)) = attrs.iter_mut().find(|(k, _)| *k == 0) {
                let fraction = if dist.is_trash && !dist.is_worn && rng.below(2) == 0 {
                    0.
                } else {
                    rng.below(1 << 24) as f32 / (1 << 24) as f32
                };
                *v = (fraction * ratio).to_be_bytes();
            }
            if let Some(changed) = item.with_weapon_attributes(&attrs) {
                item = changed;
            }
        }
        item
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_loot_quality() {
        let media = crate::find_media_dir().unwrap();
        let scripts = crate::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let normal = Distribution::default();
        let trash = Distribution {
            is_trash: true,
            ..Default::default()
        };
        let worn = Distribution {
            is_worn: true,
            ..Default::default()
        };
        for (name, expected) in [
            ("Base.CigarettePack", 0.8778),
            ("Base.Lighter", 0.87914),
            ("Base.Hammer", 0.36364),
            ("Base.Axe", 0.37143),
            ("Base.KitchenKnife", 0.),
            ("Base.BaseballBat", 0.),
        ] {
            let reg = catalog.lookup(name).unwrap();
            let script = &catalog.info(reg).unwrap().script;
            let max = script.condition_max;
            let full = item_build::full_uses(script.use_delta);
            let fresh = catalog.build(reg, 1, 77).unwrap();
            let draw = |seed, dist, shop, nested| {
                catalog.loot_quality(fresh.clone(), seed, dist, shop, nested)
            };
            let uses = |it: &ItemRecord| it.base_fields().unwrap().uses.unwrap_or(1);
            let mut changed = 0;
            let mut dull = 0;
            let mut nested_changed = 0;
            let mut one = 0;
            for seed in 0..10000 {
                let item = draw(seed, &normal, false, false);
                let bin = draw(seed, &trash, false, false);
                let bag = draw(seed, &normal, false, true);
                let used = draw(seed, &worn, false, false);
                if seed < 100 {
                    assert_eq!(item, draw(seed, &normal, false, false));
                    assert_eq!(fresh, draw(seed, &normal, true, false));
                }
                if script.kind == "drainable" {
                    assert!((1..=full).contains(&uses(&item)));
                    changed += i32::from(uses(&item) < full);
                    one += i32::from(uses(&bin) == 1);
                    assert!((1..=full).contains(&uses(&used)));
                } else {
                    assert_eq!(bin.condition(), Some(1));
                    assert!((1..=max).contains(&used.condition().unwrap_or(max)));
                    changed += i32::from(item.condition().unwrap_or(max) < max);
                    nested_changed += i32::from(bag.condition().unwrap_or(max) < max);
                    for (key, v) in item.weapon_attributes().unwrap_or_default() {
                        if key == 0 {
                            let sharp = f32::from_be_bytes(v);
                            assert!((0.0..=1.0).contains(&sharp));
                            dull += i32::from(sharp < 1.0);
                        }
                        if key == 1 {
                            assert_eq!(Some(i32::from_be_bytes(v)), script.head_condition);
                        }
                    }
                }
            }
            println!("{name} partial={changed} dull={dull} bag={nested_changed} trash_one={one}");
            assert!((changed as f64 / 10000. - expected).abs() < 0.02);
            if script.sharpness.is_some() {
                assert!((3800..4200).contains(&dull));
            }
            if script.head_condition.is_some() {
                assert!(nested_changed > 8800);
            }
            if script.kind == "drainable" {
                assert!((8900..9300).contains(&one));
            }
        }
    }
}
