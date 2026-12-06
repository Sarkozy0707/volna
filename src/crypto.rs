use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce, aead::{Aead, Payload}};
use libp2p::{PeerId, identity};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const PROTOCOL: &[u8] = b"volna/event/v1";
pub const MAX_WIRE_BYTES: usize = 1_600_000;

pub fn hash(data: &[u8]) -> String { hex::encode(Sha256::digest(data)) }

pub fn random_key() -> [u8; 32] { let mut key = [0; 32]; OsRng.fill_bytes(&mut key); key }

pub fn seal(key: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    ensure!(data.len() <= MAX_WIRE_BYTES, "Слишком большой пакет");
    let mut nonce = [0; 12]; OsRng.fill_bytes(&mut nonce);
    let mut out = nonce.to_vec();
    out.extend(ChaCha20Poly1305::new(key.into()).encrypt(Nonce::from_slice(&nonce), Payload { msg: data, aad })
        .map_err(|_| anyhow::anyhow!("Ошибка шифрования"))?);
    Ok(out)
}

pub fn open(key: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    ensure!((28..=MAX_WIRE_BYTES + 28).contains(&data.len()), "Неверная длина пакета");
    ChaCha20Poly1305::new(key.into()).decrypt(Nonce::from_slice(&data[..12]), Payload { msg: &data[12..], aad })
        .map_err(|_| anyhow::anyhow!("Пакет не прошёл аутентификацию"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DescriptorBody { pub version: u8, pub id: String, pub name: String, pub owner: String }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Descriptor { pub body: DescriptorBody, pub public_key: Vec<u8>, pub signature: Vec<u8> }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoomSecret {
    pub descriptor: Descriptor, pub key: [u8; 32], pub peers: Vec<String>,
    #[serde(default,skip_serializing_if="Vec::is_empty")]
    pub internet:Vec<crate::auto_transport::AutoHint>,
}

impl RoomSecret {
    pub fn create(name: String, identity: &identity::Keypair) -> Result<Self> {
        ensure!(!name.trim().is_empty() && name.chars().count() <= 80, "Название: от 1 до 80 символов");
        let key = random_key();
        let public_key = identity.public().encode_protobuf();
        let mut binding = key.to_vec(); binding.extend(&public_key);
        let body = DescriptorBody { version: 1, id: hash(&binding), name: name.trim().into(), owner: identity.public().to_peer_id().to_string() };
        let bytes = serde_json::to_vec(&body)?;
        Ok(Self { descriptor: Descriptor { body, public_key: identity.public().encode_protobuf(), signature: identity.sign(&bytes)? }, key, peers: vec![],internet:vec![] })
    }
    pub fn id(&self) -> &str { &self.descriptor.body.id }
    pub fn verify(&self) -> Result<()> {
        ensure!(self.descriptor.body.version == 1, "Неподдерживаемая версия приглашения");
        let mut binding = self.key.to_vec(); binding.extend(&self.descriptor.public_key);
        ensure!(self.id() == hash(&binding), "Неверный ключ или владелец сообщества");
        ensure!(!self.descriptor.body.name.trim().is_empty() && self.descriptor.body.name.chars().count() <= 80, "Неверное имя сообщества");
        let pk = identity::PublicKey::try_decode_protobuf(&self.descriptor.public_key)?;
        ensure!(pk.to_peer_id().to_string() == self.descriptor.body.owner, "Подмена владельца");
        ensure!(pk.verify(&serde_json::to_vec(&self.descriptor.body)?, &self.descriptor.signature), "Неверная подпись сообщества");
        ensure!(self.peers.len() <= 16, "Слишком много адресов");
        for address in &self.peers { validate_address(address)?; }
        ensure!(self.internet.len()<=4,"Слишком много интернет-контактов");
        let mut contacts=std::collections::BTreeSet::new();
        for contact in &self.internet {
            crate::auto_transport::validate_hint(contact)?;
            ensure!(contacts.insert(&contact.peer),"Повтор интернет-контакта");
        }
        Ok(())
    }
    pub fn invite(&self) -> Result<String> {
        self.verify()?;let version=if self.internet.is_empty() {"volna1"} else {"volna2"};
        let value=format!("{version}:{}",URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?));
        ensure!(value.len()<=16_384,"Приглашение слишком большое");Ok(value)
    }
    pub fn from_invite(value: &str) -> Result<Self> {
        ensure!(value.len() <= 16_384, "Слишком длинное приглашение");
        let text=value.trim();
        let encoded = text.strip_prefix("volna1:").or_else(||text.strip_prefix("volna2:")).context("Вставьте приглашение Volna целиком")?;
        let room: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?)?;
        room.verify()?;ensure!(!text.starts_with("volna2:") || !room.internet.is_empty(),"В приглашении нет интернет-контакта"); Ok(room)
    }
    pub fn access_token(&self,receiver:&str)->[u8;32] {
        let mut hasher=Sha256::new();hasher.update(b"volna/automatic/access/v1/");hasher.update(self.key);hasher.update(receiver.as_bytes());hasher.finalize().into()
    }
}

pub fn validate_address(value: &str) -> Result<libp2p::Multiaddr> {
    ensure!(value.len() <= 1024, "Слишком длинный адрес");
    let address: libp2p::Multiaddr = value.parse()?;
    let parts: Vec<_> = address.iter().collect();
    use libp2p::multiaddr::Protocol as P;
    let tail = match parts.first() {
        Some(P::Ip4(ip)) if !ip.is_unspecified() && !ip.is_multicast() => &parts[1..],
        Some(P::Ip6(ip)) if !ip.is_unspecified() && !ip.is_multicast() => &parts[1..],
        Some(P::Dns(host) | P::Dns4(host) | P::Dns6(host)) if !host.is_empty() && host.len()<=253 && host.split('.').all(|label| !label.is_empty() && label.len()<=63 && label.chars().all(|c|c.is_ascii_alphanumeric() || c=='-')) => &parts[1..],
        _ => bail!("Укажите IP или домен узла"),
    };
    let tail = match tail {
        [P::Tcp(port),rest @ ..] if *port!=0 => rest,
        [P::Udp(port),P::QuicV1,rest @ ..] if *port!=0 => rest,
        _ => bail!("Поддерживаются TCP и UDP/QUIC с ненулевым портом"),
    };
    ensure!(matches!(tail,[P::P2p(_)] | [P::P2p(_),P::P2pCircuit,P::P2p(_)]),"Адрес должен завершаться PeerId; допустим один P2P relay");
    Ok(address)
}

pub fn verify_author(public_key: &[u8], author: &str, data: &[u8], signature: &[u8]) -> Result<()> {
    ensure!(public_key.len() <= 128 && signature.len() <= 128, "Неверный ключ/подпись");
    let pk = identity::PublicKey::try_decode_protobuf(public_key)?;
    let peer: PeerId = author.parse()?;
    ensure!(pk.to_peer_id() == peer && pk.verify(data, signature), "Неверная подпись автора"); Ok(())
}
