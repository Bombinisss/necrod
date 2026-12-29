use super::*;
#[test]
fn loot_assigns_stock_categories_and_keeps_home_recordings_unique() {
    let media = crate::find_media_dir().unwrap();
    let data = crate::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 31);
    let mut glovebox = ItemContainerData::new("GloveBox", 10);
    inv.fill_vehicle_loot(
        &crate::loot::Distribution {
            rolls: 2.0,
            items: vec![("Disc_Retail".into(), 10000.0)],
            ..Default::default()
        },
        [10638.5, 10270.5, 0.0],
        &mut Rng::new(33),
        &mut glovebox,
        &mut Vec::new(),
    ).unwrap();
    assert!(!glovebox.items.is_empty());
    assert!(glovebox.items.iter().all(|item| {
        data.items
            .recordings
            .item_type(item.recorded_media().unwrap())
            == Some("Base.Disc_Retail")
    }));
    let catalog = &data.items;
    let mut store = nec_persist::MemoryStore::new();
    let mut writes = Vec::new();
    assert_eq!(catalog.recordings.delay(3, 0), Some(4500));
    for name in ["Base.Disc_Retail", "Base.VHS_Retail", "Base.VHS_Home"] {
        let registry = catalog.lookup(name).unwrap();
        let mut found = false;
        for id in 1..128 {
            let fresh = catalog.build(registry, id, 10).unwrap();
            assert_eq!(fresh.recorded_media(), None);
            let item = catalog.recorded_loot(fresh.clone(), 10, Some((&store, &mut writes)));
            let actual = catalog
                .recordings
                .item_type(item.recorded_media().unwrap())
                .unwrap();
            assert_eq!(catalog.lookup(actual), Some(item.registry_id()));
            if actual != name {
                assert_eq!((name, actual), ("Base.VHS_Home", "Base.VHS_Retail"));
                continue;
            }
            if name == "Base.VHS_Home" {
                assert_eq!(writes.len(), 1);
                for _ in 0..2 {
                    let fallback =
                        catalog.recorded_loot(fresh.clone(), 10, Some((&store, &mut writes)));
                    assert_eq!(
                        catalog
                            .recordings
                            .item_type(fallback.recorded_media().unwrap()),
                        Some("Base.VHS_Retail")
                    );
                    store.commit(&writes).unwrap();
                    writes.clear();
                }
            }
            found = true;
            break;
        }
        assert!(found);
    }
}
