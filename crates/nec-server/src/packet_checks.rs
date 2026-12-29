use nec_proto::{PacketType, Reader};

// 42.22.2 PacketTypes.PacketAuthorization looks up the current role
// before parsing. Include known stock IDs without a local handler.
// The normal login gate covers LoginOnServer. None has no role requirement.
pub(super) fn privileged_packet(id: u16) -> Option<(&'static str, &'static str)> {
    Some(match id {
        27 => ("SyncPlayerStats", "CanModifyBodyStats"),
        58 => ("AnimalCommand", "AnimalCheats"),
        67 => ("ManageAnimalTrackOnWorldMap", "AnimalCheats"),
        107 => ("SandboxOptions", "SandboxOptions"),
        109 => ("MessageForAdmin", "CanSeeMessageForAdmin"),
        112 => ("WorldMessage", "WorkWithUserlog"),
        126 => ("RemoveInventoryItemFromContainer", "EditItem"),
        130 => ("AddObjectToMap", "AddItem"),
        139 => ("SledgehammerDestroy", "UseDebugContextMenu"),
        172 => ("PlayerXp", "CanModifyPlayerStatsInThePlayerStatsUI"),
        186 => ("Statistics", "GetStatistic"),
        191 => ("ClimateManagerPacket", "ClimateManager"),
        195 => ("SyncNonPvpZone", "CanSetupNonPVPZone"),
        221 => ("PlayerInventory", "InspectPlayerInventory"),
        223 => ("Teleport", "TeleportToCoordinates"),
        305 => ("DebugRemoveItem", "EditItem"),
        224 => ("InventoryRequestItem", "InspectPlayerInventory"),
        225 => ("InventoryRemoveItem", "InspectPlayerInventory"),
        226 => ("InventoryUpdateItem", "InspectPlayerInventory"),
        227 => ("ChangePlayerStats", "CanSeePlayersStats"),
        228 => ("NetworkUsers", "SeeNetworkUsers"),
        229 => ("PVPEvents", "PVPLogTool"),
        230 => ("RequestNetworkUsers", "SeeNetworkUsers"),
        231 => ("NetworkUserAction", "ModifyNetworkUsers"),
        232 => ("BanUnbanUserAction", "BanUnbanUser"),
        233 => ("TeleportUserAction", "TeleportPlayerToAnotherPlayer"),
        234 => ("TeleportToHimUserAction", "TeleportToPlayer"),
        236 => ("RequestRoles", "RolesRead"),
        237 => ("RolesEdit", "RolesWrite"),
        238 => ("RequestUserLog", "ReadUserLog"),
        239 => ("AddUserlog", "AddUserlog"),
        240 => ("RemoveUserlog", "WorkWithUserlog"),
        241 => ("AddWarningPoint", "AddUserlog"),
        256 => ("ViewedTicket", "AnswerTickets"),
        258 => ("RemoveTicket", "AnswerTickets"),
        259 => ("ViewBannedIPs", "BanUnbanUser"),
        260 => ("ViewBannedSteamIDs", "BanUnbanUser"),
        287 => ("SafezoneClaim", "CanSetupSafehouses"),
        289 => ("PopmanDebugCommand", "ConnectWithDebug"),
        290 => ("ServerDebugInfo", "ConnectWithDebug"),
        291 => ("ServerLOS", "ConnectWithDebug"),
        299 => ("DebugStory", "CreateStory"),
        _ => return None,
    })
}

// Only unconditional reads from stock server-bound LoginOnServer parsers.
// A stricter Necrod decoder, a missing entity, or unused trailing bytes
// is not evidence that the stock parser throws.
pub(super) fn stock_parse_error(kind: PacketType, payload: &[u8]) -> bool {
    use PacketType::*;
    let mut reader = Reader::new(payload);
    let minimum = match kind {
        PlayerDataRequest | WakeUpPlayer => 2,
        RequestMedicalCheck | AcceptMedicalCheck | RejectMedicalCheck => 4,
        ChangeSafety => 12,
        VehicleEnter | VehicleExit => 8,
        VehicleSwitchSeat => 12,
        VehicleCollide => 5,
        VehiclePassengerRequest => 20,
        ReadAnnotedMap => {
            let Ok(size) = reader.i16() else { return true };
            return size < 0 || reader.remaining() < size as usize;
        }
        VehiclePassengerPosition => {
            // Vehicle ID and seat precede ByteBufferReader.getUTF's signed length.
            let Ok(size) = reader.take(6).and_then(|_| reader.i16()) else {
                return true;
            };
            return size < 0 || reader.remaining() < size as usize;
        }
        VehicleRequest => {
            let Ok(count) = reader.i16() else { return true };
            return reader.remaining() / 4 < count.max(0) as usize;
        }
        RequestZipList | NotRequiredInZip => {
            // Connected Necrod sessions always own their chunk stream.
            let Ok(count) = reader.i32() else { return true };
            let stride = if kind == RequestZipList { 20 } else { 4 };
            return reader.remaining() / stride < count.max(0) as usize;
        }
        ChunkObjectStateRequest => {
            // The Java loop advances by two words and reads both coordinates
            // even on the last iteration of an odd positive count.
            let Ok(words) = reader.i32() else { return true };
            return reader.remaining() / 4 < (words.max(0) as usize).div_ceil(2);
        }
        _ => return false,
    };
    payload.len() < minimum
}

// VehiclePhysicsPacket only reads the speed tail if VehicleID resolves.
// Called on decoder failures so normal motion needs no extra lookup.
pub(super) fn physics_parse_error(payload: &[u8], known: impl FnOnce(i16) -> bool) -> bool {
    let mut reader = Reader::new(payload);
    let Ok(id) = reader.i16() else { return true };
    // Timestamp and thirteen floats precede the TransmissionNumber ordinal.
    if reader.take(8 + 13 * 4).is_err() || !matches!(reader.u8(), Ok(0..=9)) {
        return true;
    }
    let Ok(wheels) = reader.i16() else {
        return true;
    };
    let wheel_bytes = wheels.max(0) as usize * 16;
    reader.remaining() < wheel_bytes
        || (reader.remaining() < wheel_bytes + 4 && id != -1 && known(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use PacketType::*;

    #[test]
    fn physics_speed_requires_a_resolved_vehicle() {
        let mut frame = [0; 65 + 9 * 16 + 4];
        frame[1] = 4;
        frame[62] = 9;
        frame[64] = 9; // Stock reads even counts outside Necrod's supported range.
        let end = frame.len();
        for len in 0..=end {
            assert_eq!(physics_parse_error(&frame[..len], |id| id == 4), len < end);
            assert_eq!(physics_parse_error(&frame[..len], |_| false), len < end - 4);
        }
        frame[62] = 10;
        assert!(physics_parse_error(&frame, |_| true));
        frame[62] = 0;
        frame[..2].copy_from_slice(&(-1i16).to_be_bytes());
        assert!(!physics_parse_error(&frame[..end - 4], |_| true));
    }

    #[test]
    fn stock_read_boundaries_allow_trailing_data() {
        for (kind, size) in [
            (PlayerDataRequest, 2),
            (WakeUpPlayer, 2),
            (RequestMedicalCheck, 4),
            (AcceptMedicalCheck, 4),
            (RejectMedicalCheck, 4),
            (ChangeSafety, 12),
            (VehicleEnter, 8),
            (VehicleExit, 8),
            (VehicleSwitchSeat, 12),
            (VehicleCollide, 5),
            (VehiclePassengerRequest, 20),
            (VehiclePassengerPosition, 8),
            (VehicleRequest, 2),
            (RequestZipList, 4),
            (NotRequiredInZip, 4),
            (ChunkObjectStateRequest, 4),
        ] {
            for len in 0..=size + 1 {
                assert_eq!(
                    stock_parse_error(kind, &[0; 21][..len]),
                    len < size,
                    "{kind:?} {len}"
                );
            }
        }
        assert!(!stock_parse_error(VehiclePassengerResponse, &[]));
    }

    #[test]
    fn download_requests_count_only_complete_entries() {
        for (kind, stride) in [(RequestZipList, 20), (NotRequiredInZip, 4)] {
            let mut payload = vec![0; 4 + 2 * stride + 1];
            payload[3] = 2;
            assert!(stock_parse_error(kind, &payload[..payload.len() - 2]));
            assert!(!stock_parse_error(kind, &payload[..payload.len() - 1]));
            assert!(!stock_parse_error(kind, &payload));
            assert!(!stock_parse_error(kind, &(-1i32).to_be_bytes()));
        }
    }

    #[test]
    fn stock_counted_reads_distinguish_strings_entries_and_words() {
        assert!(!stock_parse_error(ReadAnnotedMap, &[0, 1, b'a']));
        assert!(stock_parse_error(ReadAnnotedMap, &[0, 2, b'a']));
        let mut position = [0; 10];
        position[7] = 2;
        position[8..].copy_from_slice("é".as_bytes());
        assert!(!stock_parse_error(VehiclePassengerPosition, &position));
        assert!(stock_parse_error(VehiclePassengerPosition, &position[..9]));
        position[6] = 255;
        assert!(stock_parse_error(VehiclePassengerPosition, &position));
        for count in [-1i16, 0, 1, 2, 3, 4, i16::MAX] {
            let vehicles = [&count.to_be_bytes()[..], &[0; 8]].concat();
            let chunks = [&i32::from(count).to_be_bytes()[..], &[0; 8]].concat();
            for bytes in 0..=8 {
                let pairs = (bytes / 4) as i16;
                assert_eq!(
                    stock_parse_error(VehicleRequest, &vehicles[..2 + bytes]),
                    count > pairs
                );
                assert_eq!(
                    stock_parse_error(ChunkObjectStateRequest, &chunks[..4 + bytes]),
                    count > 2 * pairs
                );
            }
        }
        assert!(stock_parse_error(
            ChunkObjectStateRequest,
            &i32::MAX.to_be_bytes()
        ));
    }
}
