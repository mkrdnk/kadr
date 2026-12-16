use super::*;
use kadr_storage::trakt_credentials as vault;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(super) struct Tokens {
    access_token: String,
    refresh_token: String,
    created_at: i64,
    expires_in: i64,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    profile: String,
}

impl Tokens {
    fn decode(data: Value) -> Result<Self, Failure> {
        let t: Self = serde_json::from_value(data).map_err(|_| Failure::Invalid)?;
        if t.access_token.is_empty() || t.refresh_token.is_empty() || t.expires_in <= 0 {
            return Err(Failure::Invalid);
        }
        Ok(t)
    }
    fn expiring(&self) -> bool {
        self.created_at.saturating_add(self.expires_in) <= now() + 120
    }
    pub fn load(account: &Account, profile: &str) -> Result<Self, Failure> {
        let bytes = vault::load(profile)
            .map_err(|_| Failure::Vault)?
            .ok_or(Failure::Http(401))?;
        let token: Self = serde_json::from_slice(&bytes).map_err(|_| Failure::Http(401))?;
        if token.owner != account.owner || token.profile != profile {
            return Err(Failure::Http(401));
        }
        Ok(token)
    }
    fn save(&self) -> Result<(), Failure> {
        vault::store(
            &self.profile,
            &serde_json::to_vec(self).map_err(|_| Failure::Invalid)?,
        )
        .map_err(|_| Failure::Vault)
    }
}

impl Service {
    pub(super) async fn login(&mut self, merge: bool, language: Language) -> Result<(), Failure> {
        let attempt = pkce::Attempt::new(language)?;
        let body = attempt.authorize(self).await?;
        self.status(Status::Syncing);
        let mut tokens =
            Tokens::decode(self.request("oauth/token", None, Some(&body)).await?.data)?;
        let settings = self
            .request("users/settings", Some(&tokens.access_token), None)
            .await?
            .data;
        let user = &settings["user"];
        let owner = user["ids"]["uuid"]
            .as_str()
            .or_else(|| user["uuid"].as_str())
            .filter(|s| !s.is_empty())
            .ok_or(Failure::Invalid)?;
        let name = user["username"].as_str().ok_or(Failure::Invalid)?;
        let avatar = user["images"]["avatar"]["full"]
            .as_str()
            .unwrap_or_default();
        tokens.owner = owner.into();
        tokens.profile = self.profile.clone();
        tokens.save()?;
        self.db
            .trakt_connect(owner, name, avatar, merge)
            .map_err(db_error)?;
        self.tokens = Some(tokens);
        self.avatar = None;
        self.changed();
        Ok(())
    }

    pub(super) async fn logout(&mut self) -> Result<(), Failure> {
        let account = self.db.trakt_account().map_err(db_error)?;
        let tokens = self
            .tokens
            .take()
            .or_else(|| Tokens::load(&account, &self.profile).ok());
        self.db.trakt_disconnect().map_err(db_error)?;
        self.avatar = None;
        self.changed();
        self.status(Status::Idle);
        if let Some(tokens) = tokens {
            vault::forget(&self.profile).map_err(|_| Failure::Vault)?;
            let _ = self
                .request(
                    "oauth/revoke",
                    None,
                    Some(&json!({"token":tokens.access_token,"client_id":self.id})),
                )
                .await;
        }
        Ok(())
    }

    pub(super) async fn api(&mut self, path: &str, body: Option<&Value>) -> Result<Reply, Failure> {
        for retry in [false, true] {
            let current = self.tokens.as_ref().ok_or(Failure::Http(401))?;
            if retry || current.expiring() {
                let input = json!({"refresh_token":current.refresh_token,"client_id":self.id,"grant_type":"refresh_token"});
                let reply = match self.request("oauth/token", None, Some(&input)).await {
                    Err(Failure::Http(400 | 401)) => return Err(Failure::Http(401)),
                    other => other?,
                };
                let mut next = Tokens::decode(reply.data)?;
                next.owner = self.tokens.as_ref().unwrap().owner.clone();
                next.profile = self.profile.clone();
                self.tokens = Some(next);
                self.tokens.as_ref().unwrap().save()?;
            }
            let token = self.tokens.as_ref().unwrap().access_token.clone();
            match self.request(path, Some(&token), body).await {
                Err(Failure::Http(401)) if !retry => continue,
                other => return other,
            }
        }
        Err(Failure::Http(401))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_rotation_requires_both_credentials() {
        let mut value = json!({"created_at":now(),"expires_in":86400,"access_token":"a"});
        assert!(Tokens::decode(value.clone()).is_err());
        value["refresh_token"] = json!("r");
        assert!(!Tokens::decode(value.clone()).unwrap().expiring());
        value["expires_in"] = json!(60);
        assert!(Tokens::decode(value).unwrap().expiring());
    }
}
