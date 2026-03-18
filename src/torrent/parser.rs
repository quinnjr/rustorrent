//! Torrent file parser

use std::path::{Path, PathBuf};
use std::sync::Arc;
use anyhow::{Context, Result, bail};
use lava_torrent::torrent::v1::Torrent;

use super::metadata::{TorrentMetadata, FileInfo, FilePriority, TorrentFile};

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
        
        let name = params.get("dn")
            .cloned()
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
        
        // lava_torrent::Torrent::info_hash() already returns a lowercase hex string
        let info_hash = torrent.info_hash();
        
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
                    let end_piece = ((total - 1) / piece_length) as usize;
                    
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
                            file_path = PathBuf::from(&torrent.name);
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
                    && files[0].path.to_string_lossy() == torrent.name;
                (files, total, is_single)
            }
            None => {
                // Single file torrent
                let size = torrent.length as u64;
                let files = vec![FileInfo {
                    path: PathBuf::from(&torrent.name),
                    size,
                    start_piece: 0,
                    end_piece: ((size - 1) / piece_length) as usize,
                    start_offset: 0,
                    priority: FilePriority::Normal,
                }];
                (files, size, true)
            }
        };
        
        // Extract announce list
        let announce_list: Vec<Vec<String>> = torrent.announce_list
            .as_ref()
            .map(|list| {
                list.to_vec()
            })
            .unwrap_or_default();
        
        Ok(TorrentMetadata {
            info_hash,
            name: torrent.name.clone(),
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
    pub fn decode(input: &str) -> Result<String, ()> {
        let mut result = String::new();
        let mut chars = input.chars().peekable();
        
        while let Some(c) = chars.next() {
            if c == '%' {
                let hex: String = chars.by_ref().take(2).collect();
                if hex.len() == 2 {
                    if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                        result.push(byte as char);
                        continue;
                    }
                }
                return Err(());
            } else if c == '+' {
                result.push(' ');
            } else {
                result.push(c);
            }
        }
        
        Ok(result)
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
            assert!(all_trackers.len() >= 1);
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
}
