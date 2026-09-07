//! Torrent file parser

use std::path::{Path, PathBuf};
use std::sync::Arc;
use anyhow::{Context, Result, bail};
use lava_torrent::torrent::v1::Torrent;

use super::metadata::{TorrentMetadata, FileInfo, FilePriority, TorrentFile};

/// Maximum accepted piece length. `lava_torrent` only guarantees `> 0`; an
/// absurdly large value (e.g. 2^60) would otherwise drive multi-exabyte
/// allocations in the piece readers/verifier. 256 MiB is far above any real
/// torrent.
const MAX_PIECE_LENGTH: u64 = 256 * 1024 * 1024;

/// Replacement used when a torrent name sanitizes down to nothing.
const NAME_FALLBACK: &str = "_";

/// Sanitize an untrusted torrent `name` into a single safe path component.
///
/// The name is joined into on-disk paths all over the download pipeline, so a
/// crafted name (`../..`, `/etc`, `C:\`) must never survive parsing. Path
/// separators and control characters are replaced, and a name consisting only
/// of dots (`.`, `..`, `...`) or whitespace collapses to [`NAME_FALLBACK`].
pub(crate) fn sanitize_torrent_name(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' => '_',
            c if (c as u32) < 0x20 || c == '\u{7f}' => '_',
            c => c,
        })
        .collect();
    let trimmed = replaced.trim();
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        NAME_FALLBACK.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Decode a 32-character RFC 4648 base32 info hash into its canonical
/// 40-character hex form.
///
/// Magnet links in the wild carry either form, but everything downstream —
/// the database key, `info_hash_to_bytes`, the tracker announce, the peer
/// handshake — assumes hex. Accepting base32 without converting it (as this
/// used to) produced a torrent that could never announce, never handshake and
/// never fetch metadata, with no error anywhere.
pub(crate) fn base32_info_hash_to_hex(value: &str) -> Option<String> {
    if value.len() != 32 {
        return None;
    }
    let mut bits: u32 = 0;
    let mut nbits: u32 = 0;
    let mut out = Vec::with_capacity(20);
    for c in value.chars() {
        let v: u32 = match c.to_ascii_uppercase() {
            ch @ 'A'..='Z' => ch as u32 - 'A' as u32,
            ch @ '2'..='7' => ch as u32 - '2' as u32 + 26,
            _ => return None,
        };
        bits = (bits << 5) | v;
        nbits += 5;
        if nbits >= 8 {
            nbits -= 8;
            out.push(((bits >> nbits) & 0xFF) as u8);
        }
    }
    (out.len() == 20).then(|| hex::encode(out))
}

/// Reject nonsensical or hostile piece lengths before any piece math.
fn validate_piece_length(piece_length: u64) -> Result<()> {
    if piece_length == 0 || piece_length > MAX_PIECE_LENGTH {
        bail!("invalid piece length: {} bytes", piece_length);
    }
    Ok(())
}

/// The number of piece hashes must exactly cover the file data. A mismatch
/// means excess or missing hashes (malformed or hostile torrent) which would
/// desynchronize every piece-offset calculation.
fn validate_hash_count(piece_length: u64, total_size: u64, num_pieces: usize) -> Result<()> {
    if piece_length == 0 {
        bail!("invalid piece length: 0");
    }
    let expected_pieces = total_size.div_ceil(piece_length) as usize;
    if total_size > 0 && num_pieces != expected_pieces {
        bail!(
            "piece hash count ({}) does not match data size: expected {} pieces for {} bytes",
            num_pieces, expected_pieces, total_size
        );
    }
    Ok(())
}

/// Parser for .torrent files
pub struct TorrentParser;

impl TorrentParser {
    /// Parse a .torrent file from path
    pub fn parse_file(path: impl AsRef<Path>) -> Result<TorrentFile> {
        let path = path.as_ref();
        let raw_data = std::fs::read(path)
            .with_context(|| format!("Failed to read torrent file: {}", path.display()))?;
        
        Self::parse_bytes(&raw_data)
    }
    
    /// Parse a .torrent file from bytes
    pub fn parse_bytes(data: &[u8]) -> Result<TorrentFile> {
        let torrent = Torrent::read_from_bytes(data)
            .context("Failed to parse torrent file")?;
        
        let metadata = Self::extract_metadata(&torrent)?;
        Ok(TorrentFile::new(metadata, data.to_vec()))
    }
    
    /// Parse from a magnet link (limited metadata)
    pub fn parse_magnet(magnet_uri: &str) -> Result<TorrentMetadata> {
        // Basic magnet link parsing
        if !magnet_uri.starts_with("magnet:?") {
            bail!("Invalid magnet URI");
        }
        
        let params: std::collections::HashMap<String, String> = magnet_uri[8..]
            .split('&')
            .filter_map(|pair| {
                let mut parts = pair.splitn(2, '=');
                Some((
                    parts.next()?.to_string(),
                    urlencoding::decode(parts.next()?).ok()?.to_string(),
                ))
            })
            .collect();
        
        let info_hash = params.get("xt")
            .and_then(|xt| xt.strip_prefix("urn:btih:"))
            .context("Missing or invalid info hash in magnet link")?
            .to_lowercase();

        // Validate the info hash format. BitTorrent v1 hashes are 40 hex
        // chars; 32-char base32 is also seen in the wild. Reject anything
        // else (including v2 `btmh` multihashes and junk) so we don't key a
        // torrent under an unusable identifier.
        let is_hex40 = info_hash.len() == 40
            && info_hash.bytes().all(|b| b.is_ascii_hexdigit());
        let info_hash = if is_hex40 {
            info_hash
        } else if let Some(hex) = base32_info_hash_to_hex(&info_hash) {
            // Normalise to hex immediately: a base32 hash that reaches the
            // rest of the system is unusable everywhere it is needed.
            hex
        } else {
            anyhow::bail!("Unsupported magnet info hash format: {}", info_hash);
        };

        // `dn` is attacker-controlled and ends up in filesystem paths, so
        // sanitize it before it enters the metadata.
        let name = params.get("dn")
            .map(|dn| sanitize_torrent_name(dn))
            .unwrap_or_else(|| info_hash.clone());
        
        let trackers: Vec<String> = params.iter()
            .filter(|(k, _)| k.as_str() == "tr")
            .map(|(_, v)| v.clone())
            .collect();
        
        Ok(TorrentMetadata {
            info_hash,
            name,
            total_size: 0, // Unknown until metadata received
            piece_length: 0,
            num_pieces: 0,
            piece_hashes: Arc::new(Vec::new()),
            files: Vec::new(),
            is_single_file: false,
            announce: trackers.first().cloned(),
            announce_list: if trackers.is_empty() {
                Vec::new()
            } else {
                vec![trackers]
            },
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        })
    }
    
    /// Extract metadata from parsed torrent
    fn extract_metadata(torrent: &Torrent) -> Result<TorrentMetadata> {
        let piece_length = torrent.piece_length as u64;
        // Reject nonsensical or hostile piece lengths before any piece math or
        // allocation (see `validate_piece_length`).
        validate_piece_length(piece_length)?;

        // lava_torrent::Torrent::info_hash() already returns a lowercase hex string
        let info_hash = torrent.info_hash();

        // The torrent name is untrusted and is joined into on-disk paths by
        // the download/seeding engines; sanitize it once here so every
        // consumer sees a safe single-component name.
        let name = sanitize_torrent_name(&torrent.name);
        
        let piece_hashes: Vec<[u8; 20]> = torrent.pieces
            .iter()
            .filter_map(|p| <[u8; 20]>::try_from(p.as_slice()).ok())
            .collect();
        
        let num_pieces = piece_hashes.len();
        
        // Build file list
        let (files, total_size, is_single_file) = match &torrent.files {
            Some(file_list) => {
                let mut total = 0u64;
                let mut files = Vec::new();
                
                for (idx, file) in file_list.iter().enumerate() {
                    let start_piece = (total / piece_length) as usize;
                    let start_offset = total % piece_length;
                    total += file.length as u64;
                    // Zero-length files are valid; `total` may not have advanced,
                    // so guard the `-1` against underflow.
                    let end_piece = (total.saturating_sub(1) / piece_length) as usize;
                    
                    let mut file_path = PathBuf::new();
                    for component in &file.path {
                        if !component.is_empty() {
                            file_path.push(component);
                        }
                    }

                    // Degenerate torrents may have files with empty paths
                    // (e.g. path components that are all empty strings or "/").
                    // Fall back to torrent name or a generated filename.
                    if file_path.as_os_str().is_empty() {
                        if file_list.len() == 1 {
                            file_path = PathBuf::from(&name);
                        } else {
                            file_path = PathBuf::from(format!("file_{}", idx));
                        }
                    }

                    files.push(FileInfo {
                        path: file_path,
                        size: file.length as u64,
                        start_piece,
                        end_piece,
                        start_offset,
                        priority: FilePriority::Normal,
                    });
                }
                
                // If there's exactly one file whose path matches the torrent
                // name, this is effectively a single-file torrent.
                let is_single = file_list.len() == 1
                    && files[0].path.to_string_lossy() == name;
                (files, total, is_single)
            }
            None => {
                // Single file torrent
                let size = torrent.length as u64;
                let files = vec![FileInfo {
                    path: PathBuf::from(&name),
                    size,
                    start_piece: 0,
                    end_piece: (size.saturating_sub(1) / piece_length) as usize,
                    start_offset: 0,
                    priority: FilePriority::Normal,
                }];
                (files, size, true)
            }
        };
        
        // The number of piece hashes must exactly cover the file data (see
        // `validate_hash_count`).
        validate_hash_count(piece_length, total_size, num_pieces)?;

        // Extract announce list
        let announce_list: Vec<Vec<String>> = torrent.announce_list
            .as_ref()
            .map(|list| {
                list.to_vec()
            })
            .unwrap_or_default();
        
        Ok(TorrentMetadata {
            info_hash,
            name,
            total_size,
            piece_length,
            num_pieces,
            piece_hashes: Arc::new(piece_hashes),
            files,
            is_single_file,
            announce: torrent.announce.clone(),
            announce_list,
            // These optional fields are in extra_fields but require complex BencodeElem parsing
            // For now, we set them to defaults - they can be enhanced later if needed
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: torrent.is_private(),
        })
    }

    /// Build `TorrentMetadata` from a raw bencoded info dictionary
    /// received via BEP 9 (ut_metadata). Verifies the SHA-1 hash
    /// matches `expected_info_hash`.
    pub fn parse_info_dict(info_bytes: &[u8], expected_info_hash: &str) -> Result<TorrentMetadata> {
        use sha1::{Sha1, Digest};

        let actual_hash: [u8; 20] = Sha1::digest(info_bytes).into();
        let actual_hex = hex::encode(actual_hash);
        if actual_hex != expected_info_hash.to_lowercase() {
            bail!(
                "Info dict hash mismatch: expected {}, got {}",
                expected_info_hash,
                actual_hex,
            );
        }

        // Wrap in a minimal torrent structure: d4:info<bytes>e
        // so lava_torrent can parse it.
        let mut wrapper = Vec::with_capacity(info_bytes.len() + 16);
        wrapper.extend_from_slice(b"d4:info");
        wrapper.extend_from_slice(info_bytes);
        wrapper.push(b'e');

        let torrent = Torrent::read_from_bytes(&wrapper)
            .context("Failed to parse info dict from BEP 9 metadata")?;

        Self::extract_metadata(&torrent)
    }
}

// URL encoding helper
mod urlencoding {
    /// Percent-decode a query component. Decoded `%XX` escapes are collected
    /// as raw bytes and the whole result is interpreted as UTF-8 — a multibyte
    /// character such as `%E2%80%93` ("–") must not be split into separate
    /// Latin-1 code points.
    pub fn decode(input: &str) -> Result<String, ()> {
        let mut bytes: Vec<u8> = Vec::with_capacity(input.len());
        let mut chars = input.chars().peekable();

        while let Some(c) = chars.next() {
            if c == '%' {
                let hex: String = chars.by_ref().take(2).collect();
                if hex.len() == 2 {
                    if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                        bytes.push(byte);
                        continue;
                    }
                }
                return Err(());
            } else if c == '+' {
                bytes.push(b' ');
            } else {
                let mut buf = [0u8; 4];
                bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }

        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    
    mod magnet_parsing {
        use super::*;
        
        #[test]
        fn test_basic_magnet_parse() {
            let magnet = "magnet:?xt=urn:btih:1234567890abcdef1234567890abcdef12345678&dn=Test+Torrent&tr=http://tracker.example.com/announce";
            let result = TorrentParser::parse_magnet(magnet);
            assert!(result.is_ok());
            
            let metadata = result.unwrap();
            assert_eq!(metadata.info_hash, "1234567890abcdef1234567890abcdef12345678");
            assert_eq!(metadata.name, "Test Torrent");
        }
        
        #[test]
        fn test_magnet_with_multiple_trackers() {
            let magnet = "magnet:?xt=urn:btih:abcdef1234567890abcdef1234567890abcdef12&dn=Multi+Tracker&tr=http://tracker1.com/announce&tr=http://tracker2.com/announce&tr=udp://tracker3.com:6969";
            let result = TorrentParser::parse_magnet(magnet);
            assert!(result.is_ok());
            
            let metadata = result.unwrap();
            assert_eq!(metadata.info_hash, "abcdef1234567890abcdef1234567890abcdef12");
            assert_eq!(metadata.name, "Multi Tracker");
            assert!(!metadata.announce_list.is_empty());
            // Trackers should be collected
            let all_trackers = metadata.all_trackers();
            assert!(!all_trackers.is_empty());
        }
        
        #[test]
        fn test_magnet_without_display_name() {
            let magnet = "magnet:?xt=urn:btih:fedcba0987654321fedcba0987654321fedcba09";
            let result = TorrentParser::parse_magnet(magnet);
            assert!(result.is_ok());
            
            let metadata = result.unwrap();
            // Name should default to info hash
            assert_eq!(metadata.name, metadata.info_hash);
        }
        
        #[test]
        fn test_magnet_url_encoded_name() {
            let magnet = "magnet:?xt=urn:btih:1111111111111111111111111111111111111111&dn=Hello%20World%21";
            let result = TorrentParser::parse_magnet(magnet);
            assert!(result.is_ok());
            
            let metadata = result.unwrap();
            assert_eq!(metadata.name, "Hello World!");
        }
        
        #[test]
        fn test_magnet_plus_as_space() {
            let magnet = "magnet:?xt=urn:btih:2222222222222222222222222222222222222222&dn=Test+File+Name";
            let result = TorrentParser::parse_magnet(magnet);
            assert!(result.is_ok());
            
            let metadata = result.unwrap();
            assert_eq!(metadata.name, "Test File Name");
        }
        
        #[test]
        fn test_invalid_magnet_no_prefix() {
            let result = TorrentParser::parse_magnet("http://example.com");
            assert!(result.is_err());
        }
        
        #[test]
        fn test_invalid_magnet_no_info_hash() {
            let result = TorrentParser::parse_magnet("magnet:?dn=NoHash");
            assert!(result.is_err());
        }

        #[test]
        fn test_invalid_magnet_bad_hash_format() {
            // Too short / junk info hash must be rejected, not keyed under an
            // unusable identifier.
            assert!(TorrentParser::parse_magnet("magnet:?xt=urn:btih:notahash").is_err());
            assert!(TorrentParser::parse_magnet("magnet:?xt=urn:btih:xyz!!!").is_err());
            // A 40-char but non-hex string is invalid.
            let bad = format!("magnet:?xt=urn:btih:{}", "z".repeat(40));
            assert!(TorrentParser::parse_magnet(&bad).is_err());
        }
        
        #[test]
        fn test_magnet_uppercase_hash_normalized() {
            let magnet = "magnet:?xt=urn:btih:ABCDEF1234567890ABCDEF1234567890ABCDEF12";
            let result = TorrentParser::parse_magnet(magnet);
            assert!(result.is_ok());
            
            let metadata = result.unwrap();
            assert_eq!(metadata.info_hash, "abcdef1234567890abcdef1234567890abcdef12");
        }
    }
    
    mod url_encoding {
        use super::urlencoding;
        
        #[test]
        fn test_decode_simple() {
            assert_eq!(urlencoding::decode("hello").unwrap(), "hello");
        }
        
        #[test]
        fn test_decode_space_percent() {
            assert_eq!(urlencoding::decode("hello%20world").unwrap(), "hello world");
        }
        
        #[test]
        fn test_decode_space_plus() {
            assert_eq!(urlencoding::decode("hello+world").unwrap(), "hello world");
        }
        
        #[test]
        fn test_decode_special_chars() {
            assert_eq!(urlencoding::decode("%21%40%23").unwrap(), "!@#");
        }
        
        #[test]
        fn test_decode_mixed() {
            assert_eq!(
                urlencoding::decode("file%20name+with%2Fslash").unwrap(),
                "file name with/slash"
            );
        }
        
        #[test]
        fn test_decode_incomplete_percent() {
            // Incomplete percent encoding should fail
            assert!(urlencoding::decode("test%2").is_err());
        }
        
        #[test]
        fn test_decode_invalid_hex() {
            assert!(urlencoding::decode("test%ZZ").is_err());
        }
    }

    mod piece_geometry {
        use super::super::{
            sanitize_torrent_name, validate_hash_count, validate_piece_length, MAX_PIECE_LENGTH,
            NAME_FALLBACK,
        };
        use super::super::TorrentParser;

        #[test]
        fn piece_length_bounds() {
            assert!(validate_piece_length(0).is_err(), "zero rejected");
            assert!(validate_piece_length(16 * 1024).is_ok(), "normal ok");
            assert!(validate_piece_length(MAX_PIECE_LENGTH).is_ok(), "at cap ok");
            assert!(validate_piece_length(MAX_PIECE_LENGTH + 1).is_err(), "over cap rejected");
            assert!(validate_piece_length(1u64 << 60).is_err(), "exabyte rejected");
        }

        #[test]
        fn torrent_names_are_sanitized() {
            // Traversal attempts collapse to a harmless single component.
            assert_eq!(sanitize_torrent_name("../.."), ".._..");
            assert_eq!(sanitize_torrent_name("/etc/passwd"), "_etc_passwd");
            assert_eq!(sanitize_torrent_name("..\\..\\windows"), ".._.._windows");
            // Pure-dot and empty names fall back to the placeholder.
            assert_eq!(sanitize_torrent_name(".."), NAME_FALLBACK);
            assert_eq!(sanitize_torrent_name("."), NAME_FALLBACK);
            assert_eq!(sanitize_torrent_name("   "), NAME_FALLBACK);
            assert_eq!(sanitize_torrent_name(""), NAME_FALLBACK);
            // Control characters are replaced.
            assert_eq!(sanitize_torrent_name("bad\u{0}name"), "bad_name");
            // Ordinary names survive untouched (bar surrounding whitespace).
            assert_eq!(sanitize_torrent_name("Some.Torrent-2024"), "Some.Torrent-2024");
            assert_eq!(sanitize_torrent_name("  Spaced Out  "), "Spaced Out");
        }

        #[test]
        fn magnet_display_name_is_sanitized() {
            let magnet = "magnet:?xt=urn:btih:1234567890abcdef1234567890abcdef12345678&dn=..%2F..%2Fetc";
            let metadata = TorrentParser::parse_magnet(magnet).expect("parses");
            assert_eq!(metadata.name, ".._.._etc");
            assert!(!metadata.name.contains('/'));
        }

        #[test]
        fn hash_count_must_match_div_ceil() {
            // 300 bytes / 100 piece_length = 3 pieces.
            assert!(validate_hash_count(100, 300, 3).is_ok());
            // 250 bytes / 100 = ceil 3.
            assert!(validate_hash_count(100, 250, 3).is_ok());
            assert!(validate_hash_count(100, 250, 2).is_err(), "too few");
            assert!(validate_hash_count(100, 250, 4).is_err(), "too many");
            // Empty torrent: count check is skipped.
            assert!(validate_hash_count(100, 0, 0).is_ok());
        }
    }

    mod info_dict_and_bytes {
        use super::super::TorrentParser;
        use sha1::{Digest, Sha1};

        /// A minimal, well-formed bencoded info dict for a single-file torrent.
        fn info_dict_bytes() -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(b"d6:lengthi20e4:name4:test12:piece lengthi16384e6:pieces20:");
            // Must not be valid UTF-8: lava_torrent's bencode decoder yields a
            // String (not Bytes) for a UTF-8-decodable blob, and then rejects
            // `pieces` as "not a sequence of bytes". Real piece hashes are
            // SHA-1 digests, which are effectively never valid UTF-8.
            v.extend_from_slice(&[0xFFu8; 20]);
            v.push(b'e');
            v
        }

        fn sha1_hex(data: &[u8]) -> String {
            let digest: [u8; 20] = Sha1::digest(data).into();
            hex::encode(digest)
        }

        #[test]
        fn parse_info_dict_rejects_hash_mismatch() {
            // The SHA-1 check is the *only* authentication on BEP 9 metadata:
            // a peer serving a different info dict must be rejected outright.
            let info = info_dict_bytes();
            let wrong = "0".repeat(40);
            let err = TorrentParser::parse_info_dict(&info, &wrong).unwrap_err();
            assert!(
                err.to_string().contains("hash mismatch"),
                "unexpected error: {}",
                err
            );
        }

        #[test]
        fn parse_info_dict_accepts_matching_hash() {
            let info = info_dict_bytes();
            let expected = sha1_hex(&info);
            let metadata = TorrentParser::parse_info_dict(&info, &expected)
                .expect("matching hash parses");
            assert_eq!(metadata.info_hash, expected);
            assert_eq!(metadata.name, "test");
        }

        #[test]
        fn parse_info_dict_rejects_unparseable_body_with_matching_hash() {
            // Hash check passes (we compute it ourselves), so it is the
            // bencode parse that must reject the garbage.
            let garbage = b"this is not a bencoded info dictionary";
            let expected = sha1_hex(garbage);
            let err = TorrentParser::parse_info_dict(garbage, &expected).unwrap_err();
            let msg = format!("{:#}", err);
            assert!(
                msg.contains("Failed to parse info dict"),
                "unexpected error: {}",
                msg
            );
        }

        #[test]
        fn parse_bytes_rejects_malformed_input() {
            assert!(TorrentParser::parse_bytes(b"").is_err(), "empty rejected");
            assert!(TorrentParser::parse_bytes(b"d3:foo").is_err(), "truncated dict rejected");
            assert!(
                TorrentParser::parse_bytes(b"not bencode at all").is_err(),
                "non-bencode rejected"
            );
        }

        #[test]
        fn parse_file_missing_path_reports_read_failure() {
            let dir = tempfile::tempdir().unwrap();
            let missing = dir.path().join("does-not-exist.torrent");
            let err = TorrentParser::parse_file(&missing).unwrap_err();
            let msg = format!("{:#}", err);
            assert!(
                msg.contains("Failed to read torrent file"),
                "unexpected error: {}",
                msg
            );
        }

        #[test]
        fn parse_file_reads_a_real_torrent_from_disk() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ok.torrent");
            let mut raw = Vec::new();
            raw.extend_from_slice(b"d4:info");
            raw.extend_from_slice(&info_dict_bytes());
            raw.push(b'e');
            std::fs::write(&path, &raw).unwrap();

            let parsed = TorrentParser::parse_file(&path).expect("valid torrent parses");
            assert_eq!(parsed.metadata.name, "test");
        }

        #[test]
        fn absurd_piece_length_is_rejected_end_to_end() {
            // Proves `validate_piece_length` is actually wired into
            // `extract_metadata` and not merely unit-tested in isolation.
            let huge = 1u64 << 60;
            let mut raw = Vec::new();
            raw.extend_from_slice(b"d4:infod6:lengthi");
            raw.extend_from_slice(huge.to_string().as_bytes());
            raw.extend_from_slice(b"e4:name4:test12:piece lengthi");
            raw.extend_from_slice(huge.to_string().as_bytes());
            raw.extend_from_slice(b"e6:pieces20:");
            raw.extend_from_slice(&[0xFFu8; 20]);
            raw.extend_from_slice(b"ee");

            let err = TorrentParser::parse_bytes(&raw).unwrap_err();
            let msg = format!("{:#}", err);
            assert!(
                msg.contains("invalid piece length"),
                "expected piece-length rejection, got: {}",
                msg
            );
        }
    }

    mod magnet_hash_format {
        use super::super::TorrentParser;

        fn magnet(hash: &str) -> String {
            format!("magnet:?xt=urn:btih:{}", hash)
        }

        #[test]
        fn base32_32_char_hash_is_accepted_and_normalised_to_hex() {
            // Accepted, but not kept verbatim: everything downstream (the DB
            // key, `info_hash_to_bytes`, the tracker announce, the peer
            // handshake) assumes hex, so parsing converts it.
            let hash = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
            let metadata = TorrentParser::parse_magnet(&magnet(hash)).expect("base32 accepted");
            assert_eq!(metadata.info_hash, "00443214c74254b635cf84653a56d7c675be77df");
        }

        #[test]
        fn hash_lengths_around_the_boundaries_are_rejected() {
            // One short of base32 (32) and either side of hex (40).
            assert!(TorrentParser::parse_magnet(&magnet(&"a".repeat(31))).is_err(), "31 rejected");
            assert!(TorrentParser::parse_magnet(&magnet(&"a".repeat(39))).is_err(), "39 rejected");
            assert!(TorrentParser::parse_magnet(&magnet(&"a".repeat(41))).is_err(), "41 rejected");
        }

        #[test]
        fn v2_btmh_multihash_is_rejected() {
            // `btmh` is a BitTorrent v2 multihash; there is no `btih` prefix
            // to strip, so it must not be keyed as an info hash.
            assert!(
                TorrentParser::parse_magnet("magnet:?xt=urn:btmh:1220abcdef").is_err(),
                "btmh rejected"
            );
        }
    }

    #[test]
    fn base32_magnet_hash_is_normalised_to_hex() {
        // "MFRGGZDFMZTWQ2LKNNWG23TPOBYQ====" style hashes appear in the wild.
        // Everything downstream (the DB key, info_hash_to_bytes, the tracker
        // announce, the peer handshake) assumes hex, so the conversion must
        // happen at parse time or the torrent silently never works.
        let hex = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";
        let bytes = hex::decode(hex).unwrap();

        // Encode those 20 bytes as RFC 4648 base32 by hand.
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut bits: u32 = 0;
        let mut nbits: u32 = 0;
        let mut b32 = String::new();
        for byte in &bytes {
            bits = (bits << 8) | *byte as u32;
            nbits += 8;
            while nbits >= 5 {
                nbits -= 5;
                b32.push(ALPHABET[((bits >> nbits) & 0x1F) as usize] as char);
            }
        }
        assert_eq!(b32.len(), 32);

        let parsed = TorrentParser::parse_magnet(&format!("magnet:?xt=urn:btih:{}", b32))
            .expect("a base32 magnet must parse");
        assert_eq!(parsed.info_hash, hex, "base32 must be normalised to hex");

        // Lower-case base32 is equally acceptable in a URI.
        let parsed_lower =
            TorrentParser::parse_magnet(&format!("magnet:?xt=urn:btih:{}", b32.to_lowercase()))
                .expect("lower-case base32 must parse");
        assert_eq!(parsed_lower.info_hash, hex);
    }

    #[test]
    fn magnet_hashes_that_are_neither_hex40_nor_base32_are_rejected() {
        for bad in [
            "magnet:?xt=urn:btih:tooshort",
            "magnet:?xt=urn:btih:01234567890123456789012345678901234567890",
            "magnet:?xt=urn:btmh:1220abcdef",
        ] {
            assert!(TorrentParser::parse_magnet(bad).is_err(), "must reject {}", bad);
        }
        // '1', '8' and '9' are not in the base32 alphabet.
        assert!(TorrentParser::parse_magnet("magnet:?xt=urn:btih:11111111111111111111111111111111").is_err());
    }
}
