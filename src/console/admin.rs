use laravel::console::{Console, command};
use laravel::model::{create, update};
use laravel::prelude::*;

use crate::models::User;

/// Create or update an admin account for dashboard access.
#[command("admin:create")]
async fn admin_create(
    console: &mut Console,
    #[arg(long)] email: String,
    #[arg(long)] password: Option<String>,
    #[arg(long)] name: Option<String>,
) -> laravel::Result<()> {
    let email = email.trim().to_lowercase();
    let password = match password {
        Some(password) => password,
        None => {
            let generated = generate_password();
            console.warn(format!("Generated password for {email}: {generated}"));
            generated
        }
    };
    let name = name.unwrap_or_else(|| email.split('@').next().unwrap_or("admin").to_string());
    let existing = User::first_where(User::email.eq(&email)).await?;
    match existing {
        Some(mut user) => {
            update!(user {
                name: &name,
                password: &password,
                role: "admin",
                email_verified_at: laravel::now(),
            })
            .await?;
            console.info(format!("Updated admin account {email}"));
        }
        None => {
            create!(User {
                name: &name,
                email: &email,
                password: &password,
                role: "admin",
                email_verified_at: laravel::now(),
            })
            .await?;
            console.info(format!("Created admin account {email}"));
        }
    }
    Ok(())
}

fn generate_password() -> String {
    use rand::RngExt;
    const CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut rng = rand::rng();
    (0..24)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}
