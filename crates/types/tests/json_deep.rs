//! Deep nesting stops with "stack depth limit exceeded" (like stock's
//! `check_stack_depth`) instead of overflowing the Rust stack, on a 2MB
//! thread like a connection's, at the default `max_stack_depth` too.

fn depth_err(n: usize, kb: i32) -> (Option<String>, Option<String>) {
    let s = "[".repeat(n) + &"]".repeat(n);
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let a = types::json::json_in(&s, kb)
                .err()
                .map(|e| e.message.render());
            let b = types::jsonb::jsonb_in(&s, kb, "UTF8")
                .and_then(|d| {
                    // and everything that walks the tree
                    let v = types::jsonb::decode(&d)?;
                    let _ = types::jsonb::to_string(&v);
                    let _ = types::jsonb::jsonb_hash(&v);
                    Ok(())
                })
                .err()
                .map(|e| e.message.render());
            (a, b)
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn deep_nesting() {
    let lim = "stack depth limit exceeded".to_string();
    assert_eq!(depth_err(700, 100), (None, None));
    assert_eq!(depth_err(16_000, 2048), (None, None));
    assert_eq!(
        depth_err(10_000, 100),
        (Some(lim.clone()), Some(lim.clone()))
    );
    assert_eq!(depth_err(100_000, 2048), (Some(lim.clone()), Some(lim)));
}
