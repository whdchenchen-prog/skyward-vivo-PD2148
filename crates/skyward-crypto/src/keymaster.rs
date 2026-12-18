//! The phone's older key service: Keymaster 4.x over HIDL (`/dev/hwbinder`).
//!
//! Phones whose secure world still uses the TrustZone Keymaster TA speak
//! the HIDL interfaces rather than AIDL KeyMint.  The operations this
//! recovery needs are the same as the newer service's: read what the key
//! hardware is, ask what a key allows, decrypt with a hardware-wrapped key,
//! make a storage key ephemeral for this boot, and check that the secure
//! world can unwrap a key at all.  Only the parcel layout differs: HIDL
//! hands vectors and structures over as `binder_buffer_object` records in
//! the parcel's data stream, and passes nested byte vectors (the key
//! parameters and auth token MACs) as child buffers inside their parent.

use crate::keymint::Hardware;
use crate::token::Token;
use anyhow::{bail, Context, Result};
use skyward_binder::driver::{Binder, Handle};
use skyward_binder::hidl::{self, Answer, Message};
use skyward_binder::status::Fault;

/// The descriptor used by every method inherited from Keymaster 4.0.  HIDL
/// checks this token per method, and methods keep the version that declared
/// them even when the service is reached through 4.1.
const DESCRIPTOR: &str = "android.hardware.keymaster@4.0::IKeymasterDevice";
const SERVICE_41: &str = "android.hardware.keymaster@4.1::IKeymasterDevice";
const SERVICE_40: &str = "android.hardware.keymaster@4.0::IKeymasterDevice";
const INSTANCE: &str = "default";

const GET_HARDWARE_INFO: u32 = 1;
const GET_KEY_CHARACTERISTICS: u32 = 9;
const EXPORT_KEY: u32 = 10;
const UPGRADE_KEY: u32 = 12;
const BEGIN: u32 = 16;
const UPDATE: u32 = 17;
const FINISH: u32 = 18;
const ABORT: u32 = 19;

/// The error the secure world answers when a key was made under an older
/// build of its firmware and has to be renewed before use.
const KEY_REQUIRES_UPGRADE: i32 = -62;

const KEY_FORMAT_RAW: u32 = 3;
const PURPOSE_DECRYPT: u32 = 1;
const BLOCK_MODE_GCM: u32 = 32;
const PADDING_NONE: u32 = 1;
const NONCE_BYTES: usize = 12;

/// Keyparameter tag categories and values, as Keymaster 4.x numbers them.
const TAG_KIND: i32 = -268_435_456;
const KIND_ULONG: i32 = 1_342_177_280;
const KIND_ULONG_REP: i32 = -1_610_612_736;
const KIND_DATE: i32 = 1_610_612_736;
const KIND_BYTES: i32 = -1_879_048_192;
const KIND_BIGNUM: i32 = -2_147_483_648;

const TAG_PURPOSE: i32 = 536_870_913;
const TAG_BLOCK_MODE: i32 = 536_870_916;
const TAG_PADDING: i32 = 536_870_918;
const TAG_MAC_LENGTH: i32 = 805_307_371;
const TAG_APPLICATION_ID: i32 = -1_879_047_591;
const TAG_NONCE: i32 = -1_879_047_191;

/// One key parameter handed to the key service.
enum Param {
    Enum(i32, u32),
    UInt(i32, u32),
    Bytes(i32, Vec<u8>),
}

/// Keystore2 stores the blobs of an older keymaster behind an eight-byte
/// prefix saying which key service made them; the keymaster itself was
/// given the blob without it and will not recognise one with it.
fn raw_blob(blob: &[u8]) -> Result<&[u8]> {
    match blob.strip_prefix(b"pKMblob") {
        Some(rest) => match rest.first() {
            Some(0) => Ok(&rest[1..]),
            Some(1) => bail!("the blob was made by a software key service, which this keymaster cannot use"),
            _ => Ok(blob),
        },
        None => Ok(blob),
    }
}

/// A refusal the secure world itself numbered, kept in the same `Fault`
/// shape the AIDL code uses so callers can recognise `KEY_REQUIRES_UPGRADE`
/// and other codes the same way.
fn refused(code: i32) -> anyhow::Error {
    anyhow::Error::new(Fault::Service { code, said: format!("Keymaster error {code}") })
}

/// The phone's HIDL Keymaster, as this program talks to it.
pub struct Keymaster<'a> {
    device: Handle<'a>,
}

impl<'a> Keymaster<'a> {
    /// Reach the running HIDL key service, where the phone has one.
    pub fn find(hardware: &'a Binder) -> Result<Option<Keymaster<'a>>> {
        for name in [SERVICE_41, SERVICE_40] {
            match hidl::find(hardware, name, INSTANCE) {
                Ok(Some(device)) => return Ok(Some(Keymaster { device })),
                Ok(None) => continue,
                Err(e) => return Err(e).with_context(|| format!("look up {name}/{INSTANCE}")),
            }
        }
        Ok(None)
    }

    /// What the phone says about its key hardware.
    pub fn hardware(&self) -> Result<Hardware> {
        let what = "ask the key service about itself";
        let message = Message::call(DESCRIPTOR);
        let reply = self.device.transact(GET_HARDWARE_INFO, &message).with_context(|| what)?;
        let mut read = Answer::new(reply.bytes());
        read.status().with_context(|| what)?;
        let security_level = read.i32().with_context(|| what)?;
        // Two hidl_strings: each is its 16-byte header buffer, then the
        // bytes it points at, both written as buffer objects in the reply.
        let name = read_hidl_string(&mut read).with_context(|| format!("{what}: read its name"))?;
        let author = read_hidl_string(&mut read).with_context(|| format!("{what}: read its author"))?;
        Ok(Hardware { version: 4, security_level, name, author })
    }

    /// Turn a key that only the storage hardware can use into the form it
    /// takes for this start of the phone.
    pub fn ephemeral_storage_key(&self, key: &[u8]) -> Result<Vec<u8>> {
        match self.export_raw(key) {
            Err(e) if skyward_binder::status::refused_with(&e) == Some(KEY_REQUIRES_UPGRADE) => {
                let renewed = self.upgrade(key, &[]).context("renew the storage key for the firmware running now")?;
                self.export_raw(&renewed)
            }
            other => other,
        }
    }

    /// What the key service says a key may be used for.
    pub fn authorizations(&self, key_blob: &[u8], app_id: &[u8]) -> Result<Vec<(i32, i64)>> {
        let what = "ask what the key may be used for";
        let blob = raw_blob(key_blob)?;
        let mut message = Message::call(DESCRIPTOR);
        message.bytes(blob);
        message.bytes(app_id);
        message.bytes(&[]);
        let reply = self.device.transact(GET_KEY_CHARACTERISTICS, &message).with_context(|| what)?;
        let mut read = Answer::new(reply.bytes());
        read.status().with_context(|| what)?;
        let code = read.i32().with_context(|| format!("{what}: read the key service's error"))?;
        if code != 0 {
            return Err(refused(code)).with_context(|| what.to_string());
        }
        read_characteristics(&mut read).with_context(|| format!("{what}: read the key characteristics"))
    }

    /// Undo an AES-GCM encryption the key service did with `key_blob`.
    pub fn gcm_decrypt(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], body: &[u8], note: Option<&Token>) -> Result<Vec<u8>> {
        let params = gcm_params(app_id, nonce);
        let operation = match self.begin(key_blob, &params, note) {
            Ok(operation) => operation,
            Err(e) if skyward_binder::status::refused_with(&e) == Some(KEY_REQUIRES_UPGRADE) => {
                let renewed = self
                    .upgrade(key_blob, &params)
                    .context("renew the key for the firmware running now")?;
                self.begin(&renewed, &params, note)?
            }
            Err(e) => return Err(e),
        };
        let mut out = self.update(operation, body, note)?;
        out.extend_from_slice(&self.finish(operation, note)?);
        Ok(out)
    }

    /// Whether the secure world will unwrap the key at all: begin a
    /// decryption under a nonce of nothing and drop it again.
    pub fn usable(&self, key_blob: &[u8], app_id: &[u8]) -> Result<()> {
        let params = gcm_params(app_id, &[0u8; NONCE_BYTES]);
        let operation = self.begin(key_blob, &params, None)?;
        self.abort(operation).context("drop the decryption")
    }

    fn export_raw(&self, key_blob: &[u8]) -> Result<Vec<u8>> {
        let what = "export a storage key";
        let mut message = Message::call(DESCRIPTOR);
        message.u32(KEY_FORMAT_RAW);
        message.bytes(raw_blob(key_blob)?);
        message.bytes(&[]);
        message.bytes(&[]);
        let reply = self.device.transact(EXPORT_KEY, &message).with_context(|| what)?;
        let mut read = Answer::new(reply.bytes());
        read.status().with_context(|| what)?;
        let code = read.i32().with_context(|| format!("{what}: read the key service's error"))?;
        if code != 0 {
            return Err(refused(code)).with_context(|| what.to_string());
        }
        read_vec_bytes(&mut read).with_context(|| format!("{what}: read the exported key"))
    }

    fn upgrade(&self, key_blob: &[u8], params: &[Param]) -> Result<Vec<u8>> {
        let what = "renew the key";
        let mut message = Message::call(DESCRIPTOR);
        message.bytes(raw_blob(key_blob)?);
        write_params(&mut message, params);
        let reply = self.device.transact(UPGRADE_KEY, &message).with_context(|| what)?;
        let mut read = Answer::new(reply.bytes());
        read.status().with_context(|| what)?;
        let code = read.i32().with_context(|| format!("{what}: read the key service's error"))?;
        if code != 0 {
            return Err(refused(code)).with_context(|| what.to_string());
        }
        read_vec_bytes(&mut read).with_context(|| format!("{what}: read the renewed key"))
    }

    fn begin(&self, key_blob: &[u8], params: &[Param], note: Option<&Token>) -> Result<u64> {
        let what = "start a decryption";
        let mut message = Message::call(DESCRIPTOR);
        message.u32(PURPOSE_DECRYPT);
        message.bytes(raw_blob(key_blob)?);
        write_params(&mut message, params);
        write_auth_token(&mut message, note);
        let reply = self.device.transact(BEGIN, &message).with_context(|| what)?;
        let mut read = Answer::new(reply.bytes());
        read.status().with_context(|| what)?;
        let code = read.i32().with_context(|| format!("{what}: read the key service's error"))?;
        if code != 0 {
            return Err(refused(code)).with_context(|| what.to_string());
        }
        consume_params(&mut read).with_context(|| format!("{what}: skip the parameters the decryption came back with"))?;
        read.u64().with_context(|| format!("{what}: read the operation handle"))
    }

    fn update(&self, operation: u64, input: &[u8], note: Option<&Token>) -> Result<Vec<u8>> {
        let what = "feed the decryption";
        let mut message = Message::call(DESCRIPTOR);
        message.u64(operation);
        write_params(&mut message, &[]);
        message.bytes(input);
        write_auth_token(&mut message, note);
        write_zero_verification(&mut message);
        let reply = self.device.transact(UPDATE, &message).with_context(|| what)?;
        let mut read = Answer::new(reply.bytes());
        read.status().with_context(|| what)?;
        let code = read.i32().with_context(|| format!("{what}: read the key service's error"))?;
        if code != 0 {
            return Err(refused(code)).with_context(|| what.to_string());
        }
        read.i32().with_context(|| format!("{what}: read how much the decryption took"))?;
        consume_params(&mut read).with_context(|| format!("{what}: skip the parameters the decryption came back with"))?;
        read_vec_bytes(&mut read).with_context(|| format!("{what}: read what the decryption gave back"))
    }

    fn finish(&self, operation: u64, note: Option<&Token>) -> Result<Vec<u8>> {
        let what = "close the decryption";
        let mut message = Message::call(DESCRIPTOR);
        message.u64(operation);
        write_params(&mut message, &[]);
        message.bytes(&[]);
        message.bytes(&[]);
        write_auth_token(&mut message, note);
        write_zero_verification(&mut message);
        let reply = self.device.transact(FINISH, &message).with_context(|| what)?;
        let mut read = Answer::new(reply.bytes());
        read.status().with_context(|| what)?;
        let code = read.i32().with_context(|| format!("{what}: read the key service's error"))?;
        if code != 0 {
            return Err(refused(code)).with_context(|| what.to_string());
        }
        consume_params(&mut read).with_context(|| format!("{what}: skip the parameters the decryption came back with"))?;
        read_vec_bytes(&mut read).with_context(|| format!("{what}: read what the decryption ended with"))
    }

    fn abort(&self, operation: u64) -> Result<()> {
        let what = "drop the decryption";
        let mut message = Message::call(DESCRIPTOR);
        message.u64(operation);
        let reply = self.device.transact(ABORT, &message).with_context(|| what)?;
        let mut read = Answer::new(reply.bytes());
        read.status().with_context(|| what)?;
        let code = read.i32().with_context(|| format!("{what}: read the key service's error"))?;
        if code != 0 {
            return Err(refused(code)).with_context(|| what.to_string());
        }
        Ok(())
    }
}

/// The parameters a GCM decryption is begun with.  Bound values are named
/// only where there is something to bind to.
fn gcm_params(app_id: &[u8], nonce: &[u8]) -> Vec<Param> {
    // Keymaster takes the purpose as its own argument, and the key already
    // carries the block mode and padding it may use; vold names only these
    // when it starts a decryption.
    let mut params = vec![
        Param::Enum(TAG_BLOCK_MODE, BLOCK_MODE_GCM),
        Param::Enum(TAG_PADDING, PADDING_NONE),
        Param::UInt(TAG_MAC_LENGTH, 128),
    ];
    if !app_id.is_empty() {
        params.push(Param::Bytes(TAG_APPLICATION_ID, app_id.to_vec()));
    }
    params.push(Param::Bytes(TAG_NONCE, nonce.to_vec()));
    params
}

/// Write a `vec<KeyParameter>` argument: a 16-byte vector header buffer,
/// the array of 32-byte parameters inside it, and each parameter's blob as
/// a child of the array at the parameter's own blob header offset.  HIDL
/// writes a child buffer for every element, even one whose blob is empty.
fn write_params(message: &mut Message, params: &[Param]) {
    let count = params.len();
    let mut array = vec![0u8; count * 32];
    let mut blobs: Vec<(u64, usize)> = Vec::with_capacity(count);
    for (i, param) in params.iter().enumerate() {
        let base = i * 32;
        match param {
            Param::Enum(tag, value) | Param::UInt(tag, value) => {
                array[base..base + 4].copy_from_slice(&tag.to_le_bytes());
                array[base + 8..base + 12].copy_from_slice(&value.to_le_bytes());
                blobs.push((message.keep(Vec::new()), 0));
            }
            Param::Bytes(tag, data) => {
                array[base..base + 4].copy_from_slice(&tag.to_le_bytes());
                let at = message.keep(data.clone());
                array[base + 16..base + 24].copy_from_slice(&at.to_le_bytes());
                array[base + 24..base + 28].copy_from_slice(&(data.len() as u32).to_le_bytes());
                blobs.push((at, data.len()));
            }
        }
    }
    let array_at = message.keep(array);
    let mut header = [0u8; 16];
    header[0..8].copy_from_slice(&array_at.to_le_bytes());
    header[8..12].copy_from_slice(&(count as u32).to_le_bytes());
    let header_at = message.keep(header.to_vec());
    let header_handle = message.buffer(header_at, 16, None);
    let array_handle = message.buffer(array_at, count * 32, Some((header_handle, 0)));
    for (i, (at, length)) in blobs.into_iter().enumerate() {
        message.buffer(at, length, Some((array_handle, i * 32 + 0x10)));
    }
}

/// Write a `HardwareAuthToken` argument; an absent note is the all-zero
/// token with an empty MAC.
fn write_auth_token(message: &mut Message, note: Option<&Token>) {
    let (challenge, user, authenticator, kind, when, mac) = match note {
        Some(token) => (
            token.challenge as u64,
            token.user as u64,
            token.authenticator as u64,
            token.kind as u32,
            token.when as u64,
            token.mac.clone(),
        ),
        None => (0, 0, 0, 0, 0, Vec::new()),
    };
    let mac_at = message.keep(mac.clone());
    let mut raw = vec![0u8; 0x38];
    raw[0..8].copy_from_slice(&challenge.to_le_bytes());
    raw[8..16].copy_from_slice(&user.to_le_bytes());
    raw[16..24].copy_from_slice(&authenticator.to_le_bytes());
    raw[24..28].copy_from_slice(&kind.to_le_bytes());
    raw[32..40].copy_from_slice(&when.to_le_bytes());
    raw[40..48].copy_from_slice(&mac_at.to_le_bytes());
    raw[48..52].copy_from_slice(&(mac.len() as u32).to_le_bytes());
    let at = message.keep(raw);
    let handle = message.buffer(at, 0x38, None);
    message.buffer(mac_at, mac.len(), Some((handle, 0x28)));
}

/// Write the empty `VerificationToken`: no verified parameters, security
/// level software, empty MAC.
fn write_zero_verification(message: &mut Message) {
    let params_at = message.keep(Vec::new());
    let mac_at = message.keep(Vec::new());
    let mut raw = vec![0u8; 0x38];
    raw[0x10..0x18].copy_from_slice(&params_at.to_le_bytes());
    raw[0x28..0x30].copy_from_slice(&mac_at.to_le_bytes());
    let at = message.keep(raw);
    let handle = message.buffer(at, 0x38, None);
    message.buffer(params_at, 0, Some((handle, 0x10)));
    message.buffer(mac_at, 0, Some((handle, 0x28)));
}

/// Read a `vec<uint8_t>` answer: its 16-byte vector header buffer, then the
/// data buffer the header points at.
fn read_vec_bytes(read: &mut Answer) -> Result<Vec<u8>> {
    let header = read.pointed().context("read the vector header")?;
    if header.len() < 16 {
        bail!("the vector header is {} bytes", header.len());
    }
    let length = u32::from_le_bytes(header[8..12].try_into().expect("four bytes")) as usize;
    let data = read.buffer().context("read the vector data")?.unwrap_or(&[]);
    if data.len() < length {
        bail!("the vector says {length} bytes and carries {}", data.len());
    }
    Ok(data[..length].to_vec())
}

/// Read a `string` answer: its 16-byte hidl_string header buffer, then the
/// bytes it points at, less the terminator the count leaves out.
fn read_hidl_string(read: &mut Answer) -> Result<String> {
    let bytes = read_vec_bytes(read)?;
    Ok(String::from_utf8_lossy(bytes.strip_suffix(&[0]).unwrap_or(bytes.as_slice())).into_owned())
}

/// Read one `vec<KeyParameter>` answer, consuming its header, array and
/// per-element blob buffers, and give each parameter's tag and value the
/// way `authorizations` reports them.
fn read_params(read: &mut Answer) -> Result<Vec<(i32, i64)>> {
    let header = read.pointed().context("read the parameter vector header")?;
    if header.len() < 16 {
        bail!("the parameter vector header is {} bytes", header.len());
    }
    let count = u32::from_le_bytes(header[8..12].try_into().expect("four bytes")) as usize;
    let array = read.buffer().context("read the parameter array")?.unwrap_or(&[]);
    if array.len() < count * 32 {
        bail!("the vector says {count} parameters and carries {} bytes", array.len());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let element = &array[i * 32..(i + 1) * 32];
        let tag = i32::from_le_bytes(element[0..4].try_into().expect("four bytes"));
        let value = match tag & TAG_KIND {
            KIND_ULONG | KIND_ULONG_REP | KIND_DATE => i64::from_le_bytes(element[8..16].try_into().expect("eight bytes")),
            KIND_BYTES | KIND_BIGNUM => u32::from_le_bytes(element[24..28].try_into().expect("four bytes")) as i64,
            _ => i32::from_le_bytes(element[8..12].try_into().expect("four bytes")) as i64,
        };
        out.push((tag, value));
        read.buffer().context("skip a parameter's blob")?;
    }
    Ok(out)
}

/// Read a `KeyCharacteristics` answer: the 32-byte structure containing two
/// parameter vector headers, then each vector's array and blob buffers.
fn read_characteristics(read: &mut Answer) -> Result<Vec<(i32, i64)>> {
    let structure = read.pointed().context("read the key characteristics structure")?;
    if structure.len() < 32 {
        bail!("the key characteristics structure is {} bytes", structure.len());
    }
    let software = u32::from_le_bytes(structure[8..12].try_into().expect("four bytes")) as usize;
    let hardware = u32::from_le_bytes(structure[24..28].try_into().expect("four bytes")) as usize;
    let mut out = Vec::with_capacity(software + hardware);
    for (label, count) in [("software", software), ("hardware", hardware)] {
        let array = read
            .buffer()
            .with_context(|| format!("read the {label} parameter array"))?
            .unwrap_or(&[]);
        if array.len() < count * 32 {
            bail!("the {label} vector says {count} parameters and carries {} bytes", array.len());
        }
        for i in 0..count {
            let element = &array[i * 32..(i + 1) * 32];
            let tag = i32::from_le_bytes(element[0..4].try_into().expect("four bytes"));
            let value = match tag & TAG_KIND {
                KIND_ULONG | KIND_ULONG_REP | KIND_DATE => i64::from_le_bytes(element[8..16].try_into().expect("eight bytes")),
                KIND_BYTES | KIND_BIGNUM => u32::from_le_bytes(element[24..28].try_into().expect("four bytes")) as i64,
                _ => i32::from_le_bytes(element[8..12].try_into().expect("four bytes")) as i64,
            };
            out.push((tag, value));
            read.buffer()
                .with_context(|| format!("skip the blob of {label} parameter {i}"))?;
        }
    }
    Ok(out)
}

/// Skip over a `vec<KeyParameter>` answer whose contents are not wanted,
/// consuming its header, array and per-element blob buffers.
fn consume_params(read: &mut Answer) -> Result<()> {
    let header = read.pointed().context("read the parameter vector header")?;
    if header.len() < 16 {
        bail!("the parameter vector header is {} bytes", header.len());
    }
    let count = u32::from_le_bytes(header[8..12].try_into().expect("four bytes")) as usize;
    let array = read.buffer().context("read the parameter array")?.unwrap_or(&[]);
    if array.len() < count * 32 {
        bail!("the vector says {count} parameters and carries {} bytes", array.len());
    }
    for _ in 0..count {
        read.buffer().context("skip a parameter's blob")?;
    }
    Ok(())
}
