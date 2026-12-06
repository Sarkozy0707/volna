use volna::{contracts::ChannelKind, crypto::{self, RoomSecret}, model::{Attachment, EventKind, RoomState, SignedEvent}, storage::Store};
use libp2p::identity;

fn setup() -> (identity::Keypair, RoomSecret, SignedEvent, String) {
    let owner=identity::Keypair::generate_ed25519();
    let room=RoomSecret::create("Тестовое сообщество".into(),&owner).unwrap();
    let channel=uuid::Uuid::new_v4().to_string();
    let event=SignedEvent::create(room.id().into(),"Анна".into(),1,EventKind::ChannelCreate { id:channel.clone(),name:"общий".into(),kind:ChannelKind::Text },&owner).unwrap();
    (owner,room,event,channel)
}

#[test]
fn ciphertext_tampering_and_wrong_community_keys_fail() {
    let (_,room,event,_)=setup();
    let wire=event.encrypt(&room).unwrap();
    assert_eq!(SignedEvent::decrypt(&room,&wire).unwrap().body.id,event.body.id);
    let mut broken=wire.clone(); broken[20]^=1;
    assert!(SignedEvent::decrypt(&room,&broken).is_err());
    assert!(crypto::open(&crypto::random_key(),room.id().as_bytes(),&wire).is_err());
    assert!(crypto::open(&room.key,b"another-room",&wire).is_err());
}

#[test]
fn signing_covers_author_and_contents_in_replicated_history() {
    let (_,room,mut event,_)=setup();
    event.verify(&room).unwrap();
    event.body.nickname="Подмена".into(); assert!(event.verify(&room).is_err());
    let (_,_,mut event,_)=setup();
    event.body.author=identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
    assert!(event.verify(&room).is_err());
}

#[test]
fn invites_are_signed_and_bound_to_key_and_owner() {
    let (_,room,_,_)=setup();
    let value=room.invite().unwrap();
    assert_eq!(RoomSecret::from_invite(&value).unwrap().id(),room.id());
    let mut wrong=room.clone();wrong.descriptor.body.name="Подменённое сообщество".into();assert!(wrong.verify().is_err());
    let mut wrong=room.clone();wrong.key=crypto::random_key();assert!(wrong.verify().is_err());
    assert!(RoomSecret::from_invite("volna1:invalid").is_err());
}

#[test]
fn internet_invites_keep_owner_binding_and_reject_substituted_or_duplicate_contacts() {
    let (_, mut room, _, _) = setup();
    let endpoint = iroh::SecretKey::from_bytes(&[17; 32]).public();
    room.internet.push(volna::auto_transport::AutoHint {
        peer: volna::auto_transport::peer_for_endpoint(endpoint).unwrap().to_string(),
        endpoint: iroh::EndpointAddr::new(endpoint).with_ip_addr("127.0.0.1:12345".parse().unwrap()),
    });
    let invitation = room.invite().unwrap();
    assert!(invitation.starts_with("volna2:"));
    let imported = RoomSecret::from_invite(&invitation).unwrap();
    assert_eq!(imported.id(), room.id());
    assert_eq!(imported.internet, room.internet);
    let mut changed = imported.clone();
    changed.internet[0].peer = identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
    assert!(changed.verify().is_err());
    let mut duplicate = imported.clone();
    duplicate.internet.push(imported.internet[0].clone());
    assert!(duplicate.invite().is_err());
    let mut wrong_owner = imported;
    wrong_owner.descriptor.body.owner = identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
    assert!(wrong_owner.invite().is_err());
    // Schema1 profiles and invitations from before the optional contact field remain readable.
    room.internet.clear();
    let mut legacy = serde_json::to_value(&room).unwrap();
    legacy.as_object_mut().unwrap().remove("internet");
    let restored: RoomSecret = serde_json::from_value(legacy).unwrap();
    assert!(restored.internet.is_empty());
    assert!(restored.invite().unwrap().starts_with("volna1:"));
}

#[test]
fn automatic_admission_is_bound_to_both_community_and_receiver() {
    let (_, room, _, _) = setup();
    let alice = identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
    let bob = identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
    assert_ne!(room.access_token(&alice), room.access_token(&bob));
    let (_, other_room, _, _) = setup();
    assert_ne!(room.access_token(&alice), other_room.access_token(&alice));
    let restored = RoomSecret::from_invite(&room.invite().unwrap()).unwrap();
    assert_eq!(room.access_token(&alice), restored.access_token(&alice));
}

#[test]
fn membership_secret_does_not_grant_owner_administration() {
    let (_,room,channel_event,channel)=setup();
    let attacker=identity::Keypair::generate_ed25519();
    let forged=SignedEvent::create(room.id().into(),"Гость".into(),2,EventKind::ChannelCreate { id:uuid::Uuid::new_v4().to_string(),name:"подмена".into(),kind:ChannelKind::Text },&attacker).unwrap();
    forged.verify(&room).unwrap();
    let state=RoomState::build(&room,&[forged.clone(),channel_event]);
    assert!(!state.applied.contains(&forged.body.id));assert_eq!(state.channels[0].id,channel);assert_eq!(state.channels.len(),1);
}

#[test]
fn another_member_cannot_edit_or_delete_a_message() {
    let (owner,room,channel_event,channel)=setup();
    let member=identity::Keypair::generate_ed25519();
    let message=SignedEvent::create(room.id().into(),"Анна".into(),2,EventKind::Message { channel_id:channel.clone(),text:"Оригинал".into(),attachment:None },&owner).unwrap();
    let edit=SignedEvent::create(room.id().into(),"Гость".into(),3,EventKind::Edit { message_id:message.body.id.clone(),text:"Взлом".into() },&member).unwrap();
    let delete=SignedEvent::create(room.id().into(),"Гость".into(),4,EventKind::Delete { message_id:message.body.id.clone() },&member).unwrap();
    let state=RoomState::build(&room,&[delete,edit,message,channel_event]);
    assert_eq!(state.messages[&channel].len(),1);assert_eq!(state.messages[&channel][0].text,"Оригинал");
}

#[test]
fn replica_order_and_duplicate_delivery_converge() {
    let (owner,room,channel_event,channel)=setup();
    let message=SignedEvent::create(room.id().into(),"Анна".into(),2,EventKind::Message { channel_id:channel.clone(),text:"До".into(),attachment:None },&owner).unwrap();
    let edit=SignedEvent::create(room.id().into(),"Анна".into(),3,EventKind::Edit { message_id:message.body.id.clone(),text:"После".into() },&owner).unwrap();
    let a=RoomState::build(&room,&[channel_event.clone(),message.clone(),edit.clone()]);
    let b=RoomState::build(&room,&[edit,message.clone(),channel_event,message]);
    assert_eq!(a.messages[&channel][0].text,b.messages[&channel][0].text);assert_eq!(b.messages[&channel].len(),1);assert_eq!(a.applied,b.applied);
}

#[test]
fn attachments_are_bounded_content_verified_and_never_paths() {
    assert!(Attachment::from_bytes("../escape.txt".into(),b"data").is_err());
    assert!(Attachment::from_bytes("C:\\escape.txt".into(),b"data").is_err());
    assert!(Attachment::from_bytes("big.bin".into(),&vec![0;256*1024+1]).is_err());
    let mut attachment=Attachment::from_bytes("test.txt".into(),b"hello").unwrap();
    assert_eq!(attachment.bytes().unwrap(),b"hello");attachment.hash="bad".into();assert!(attachment.bytes().is_err());
}

#[test]
fn profile_identity_and_encrypted_history_survive_restart() {
    let path=std::env::temp_dir().join(format!("volna-test-{}",uuid::Uuid::new_v4()));
    let (owner,room,event,_)=setup();
    let peer;
    {
        let store=Store::open(&path).unwrap();
        peer=store.identity().unwrap().public().to_peer_id();store.save_room(&room).unwrap();
        assert!(store.insert(&room,&event,&event.encrypt(&room).unwrap()).unwrap());
        assert!(!store.insert(&room,&event,&event.encrypt(&room).unwrap()).unwrap());
        let (cursor,items,more)=store.page(room.id(),0).unwrap();assert!(cursor>0);assert_eq!(items.len(),1);assert!(!more);
    }
    {
        let store=Store::open(&path).unwrap();assert_eq!(store.identity().unwrap().public().to_peer_id(),peer);
        assert_eq!(store.events(&store.rooms().unwrap()[0]).unwrap()[0].body.id,event.body.id);
        assert_ne!(peer,owner.public().to_peer_id());
    }
    // Test owns exactly this newly-created unique directory.
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn manual_addresses_require_expected_peer_and_limited_transports() {
    let peer=identity::Keypair::generate_ed25519().public().to_peer_id();
    assert!(crypto::validate_address(&format!("/ip4/127.0.0.1/tcp/9000/p2p/{peer}")).is_ok());
    assert!(crypto::validate_address("/ip4/127.0.0.1/tcp/9000").is_err());
    assert!(crypto::validate_address(&format!("/dns4/participant.example/tcp/9000/p2p/{peer}")).is_ok());
    assert!(crypto::validate_address(&format!("/dns4/bad_name/tcp/9000/p2p/{peer}")).is_err());
    assert!(crypto::validate_address(&format!("/ip4/0.0.0.0/tcp/9000/p2p/{peer}")).is_err());
}

#[test]
fn hostile_remote_clock_does_not_poison_local_sequence_even_after_restart() {
    let (owner,room,channel_event,channel)=setup();
    let attacker=identity::Keypair::generate_ed25519();
    let hostile=SignedEvent::create(room.id().into(),"Гость".into(),i64::MAX as u64-1,EventKind::Message { channel_id:channel.clone(),text:"hostile clock".into(),attachment:None },&attacker).unwrap();
    hostile.verify(&room).unwrap();
    let path=std::env::temp_dir().join(format!("volna-clock-{}",uuid::Uuid::new_v4()));
    {
        let store=Store::open(&path).unwrap();store.save_room(&room).unwrap();
        for event in [&hostile,&channel_event] { store.insert(&room,event,&event.encrypt(&room).unwrap()).unwrap(); }
    }
    {
        let store=Store::open(&path).unwrap();let mut events=store.events(&room).unwrap();
        let next=volna::model::local_sequence(&owner.public().to_peer_id().to_string(),events.iter())+1;
        assert_eq!(next,2);
        let local=SignedEvent::create(room.id().into(),"Анна".into(),next,EventKind::Message { channel_id:channel.clone(),text:"still works".into(),attachment:None },&owner).unwrap();
        local.verify(&room).unwrap();events.push(local.clone());
        assert!(RoomState::build(&room,&events).applied.contains(&local.body.id));
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn event_identity_cannot_be_reused_for_another_author() {
    let (_,room,event,_)=setup();let member=identity::Keypair::generate_ed25519();
    let mut fake=SignedEvent::create(room.id().into(),"Гость".into(),1,EventKind::Join,&member).unwrap();
    fake.body.id=event.body.id;
    let mut signed=crypto::PROTOCOL.to_vec();signed.extend(serde_json::to_vec(&fake.body).unwrap());
    fake.signature=member.sign(&signed).unwrap();
    assert!(fake.verify(&room).is_err());
}

#[test]
fn owner_binding_prevents_reissued_invite_takeover() {
    let (_,room,_,_)=setup();let member=identity::Keypair::generate_ed25519();let mut fake=room.clone();
    fake.descriptor.body.owner=member.public().to_peer_id().to_string();fake.descriptor.public_key=member.public().encode_protobuf();
    fake.descriptor.signature=member.sign(&serde_json::to_vec(&fake.descriptor.body).unwrap()).unwrap();
    assert!(fake.verify().is_err());
}

#[test]
fn same_profile_cannot_be_opened_twice_and_lock_recovers_after_close() {
    let path=std::env::temp_dir().join(format!("volna-lock-{}",uuid::Uuid::new_v4()));
    let store=Store::open(&path).unwrap();assert!(Store::open(&path).is_err());drop(store);
    drop(Store::open(&path).unwrap());std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn multiple_maximum_attachments_fit_an_encrypted_history_page() {
    use base64::{Engine as _,engine::general_purpose::STANDARD};
    let (owner,room,channel_event,channel)=setup();
    let path=std::env::temp_dir().join(format!("volna-page-{}",uuid::Uuid::new_v4()));
    {
        let store=Store::open(&path).unwrap();store.save_room(&room).unwrap();
        store.insert(&room,&channel_event,&channel_event.encrypt(&room).unwrap()).unwrap();
        for seq in 2..5 {
            let a=Attachment::from_bytes(format!("test{seq}.bin"),&vec![seq as u8;256*1024]).unwrap();
            let event=SignedEvent::create(room.id().into(),"Анна".into(),seq,EventKind::Message { channel_id:channel.clone(),text:String::new(),attachment:Some(a) },&owner).unwrap();
            store.insert(&room,&event,&event.encrypt(&room).unwrap()).unwrap();
        }
        let mut after=0;let mut total=0;
        loop {
            let (cursor,events,more)=store.page(room.id(),after).unwrap();total+=events.len();
            let response=volna::network::ResponseBody::Sync { nonce:[0;16],cursor,more,events:events.into_iter().map(|e|STANDARD.encode(e)).collect() };
            let plain=serde_json::to_vec(&response).unwrap();assert!(plain.len()<=crypto::MAX_WIRE_BYTES);
            let wire=crypto::seal(&room.key,room.id().as_bytes(),&plain).unwrap();assert_eq!(crypto::open(&room.key,room.id().as_bytes(),&wire).unwrap(),plain);
            if !more { break; }assert!(cursor>after);after=cursor;
        }
        assert_eq!(total,4);
    }
    std::fs::remove_dir_all(path).unwrap();
}
