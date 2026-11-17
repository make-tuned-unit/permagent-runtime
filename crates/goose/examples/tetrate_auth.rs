// Example of Tetrate Agent Router Service PKCE authentication
// Run with: cargo run --example tetrate_auth

use permagent::config::signup_tetrate::TetrateAuth;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("Testing Tetrate Agent Router Service PKCE flow...\n");

    // Create new PKCE auth flow
    let mut auth_flow = TetrateAuth::new()?;

    println!("Starting authentication flow...");
    println!("This will:");
    println!("1. Start a local server on a dynamic port");
    println!("2. Open your browser to the auth page");
    println!("3. Wait for the callback\n");

    // Complete the full flow
    match auth_flow.complete_flow().await {
        Ok(api_key) => {
            println!("\n✅ Authentication successful!");
            println!(
                "API Key received: {}...",
                api_key.chars().take(10).collect::<String>()
            );
            println!("\nYou can now use this API key with the Tetrate provider.");
        }
        Err(e) => {
            eprintln!("\n❌ Authentication failed: {}", e);
            eprintln!("Error details: {:?}", e);
        }
    }

    Ok(())
}

/// Test binaries and examples never act on real machine state (launchd,
/// LaunchAgent plists, the user's trading bot): see
/// `permagent::config::base::real_side_effects_forbidden`.
#[ctor::ctor(unsafe)]
fn forbid_real_side_effects_in_this_binary() {
    permagent::config::base::forbid_real_side_effects();
}
