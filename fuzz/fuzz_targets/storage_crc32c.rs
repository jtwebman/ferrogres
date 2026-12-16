#![no_main]
// Hardware / slicing-by-8 CRC32C vs the bytewise reference, any alignment.
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    storage::crc32c::check_against_ref(data);
    if let Some((_, rest)) = data.split_first() {
        storage::crc32c::check_against_ref(rest);
    }
});
