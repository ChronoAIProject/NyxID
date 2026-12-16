use super::*;

#[tokio::test]
async fn me_identity_requires_one_decoded_view_value() {
    let f = Fixture::new().await;
    let agent = f.key("proxy", false).await;
    let expected = minimal(&f.owner.id, &agent.id, &["proxy"], false, &[]);

    for credential in [
        Credential::Bearer(&agent.full_key),
        Credential::Header(&agent.full_key),
    ] {
        for query in [
            "v%69ew=identity",
            "view=ident%69ty",
            "v%69ew=ident%69ty",
            "view=identity&other=value",
        ] {
            f.send(Method::GET, &format!("{ME}?{query}"), credential)
                .await
                .identity(expected.clone());
        }
        for query in [
            "view=",
            "view=Identity",
            "v%2569ew=identity",
            "view=ident%2569ty",
            "view=identity&view=profile",
            "view=profile&view=identity",
            "v%69ew=ident%69ty&view=profile",
            "view=profile&v%69ew=ident%69ty",
        ] {
            f.send(Method::GET, &format!("{ME}?{query}"), credential)
                .await
                .agent_key_refused();
        }
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_repeated_authorization_preserves_account_first() {
    let f = Fixture::new().await;
    let (_, bearer) = f.assured_credentials().await;
    let agent = f.key("proxy", false).await;
    let profile = f.account_profile().await;

    for path in [ME, IDENTITY] {
        let account_first = f
            .send(
                Method::GET,
                path,
                Credential::TwoBearers(&bearer, &agent.full_key),
            )
            .await;
        assert_eq!(account_first.status, profile.status);
        assert_eq!(account_first.headers, profile.headers);
        assert_eq!(account_first.bytes, profile.bytes);
        f.send(
            Method::GET,
            path,
            Credential::TwoBearers(&agent.full_key, &bearer),
        )
        .await
        .agent_key_refused();
    }
    f.db.drop().await.unwrap();
}
