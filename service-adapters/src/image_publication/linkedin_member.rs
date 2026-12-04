//! The member-sharing API uses a signed Assets upload and a UGC post.
use super::*;

pub struct LinkedInMember;

const RECIPE: &str = "urn:li:digitalmediaRecipe:feedshare-image";
const CONTENT: &str = "com.linkedin.ugc.ShareContent";
const UPLOAD: &str = "com.linkedin.digitalmedia.uploading.MediaUploadHttpRequest";

fn opaque_id<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    value.strip_prefix(prefix).filter(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

impl ImagePublisher for LinkedInMember {
    fn api_origin(&self) -> &'static str {
        LinkedIn.api_origin()
    }

    fn company(&self, author: &str) -> bool {
        opaque_id(author, "urn:li:person:").is_some()
    }

    fn company_url(&self, _author: &str) -> Option<String> {
        None
    }

    fn headers(&self) -> Vec<(&'static str, &'static str)> {
        vec![("X-Restli-Protocol-Version", "2.0.0")]
    }

    fn initialize(&self, author: &str) -> ApiRequest {
        request(
            "POST",
            "/v2/assets",
            Some("action=registerUpload"),
            Some(json!({"registerUploadRequest":{
                "owner":author, "recipes":[RECIPE],
                "serviceRelationships":[{"relationshipType":"OWNER","identifier":"urn:li:userGeneratedContent"}]
            }})),
        )
    }

    fn upload(&self, body: &Value) -> Result<Upload> {
        let value = &body["value"];
        let image = value["asset"]
            .as_str()
            .filter(|s| opaque_id(s, "urn:li:digitalmediaAsset:").is_some())
            .ok_or("invalid_image")?;
        let mechanism = &value["uploadMechanism"][UPLOAD];
        let url = mechanism["uploadUrl"]
            .as_str()
            .filter(|s| self.permits_upload(s))
            .ok_or("invalid_upload_recipient")?;
        let mut headers = Vec::new();
        if let Some(required) = mechanism.get("headers") {
            for (name, value) in required.as_object().ok_or("adapter_upload_header")? {
                if name.eq_ignore_ascii_case("media-type-family") && value == "STILLIMAGE" {
                    headers.push(("media-type-family".into(), "STILLIMAGE".into()));
                } else if !name.eq_ignore_ascii_case("content-type")
                    || value != "application/octet-stream"
                {
                    return Err("adapter_upload_header");
                }
            }
        }
        Ok(Upload {
            url: url.into(),
            image: image.into(),
            // Assets supplies no expiry. The host uses this signed URL immediately,
            // within the bounded preparation attempt, and never persists it.
            expires_at_ms: i64::MAX,
            credential: UploadCredential::None,
            headers,
        })
    }

    fn upload_content_type<'a>(&self, _original: &'a str) -> &'a str {
        "application/octet-stream"
    }

    fn permits_upload(&self, url: &str) -> bool {
        upload_recipient(url)
    }

    fn image_status(&self, image: &str) -> ApiRequest {
        let id = image
            .strip_prefix("urn:li:digitalmediaAsset:")
            .unwrap_or_default();
        request(
            "GET",
            &format!("/v2/assets/{}", urlencoding::encode(id)),
            None,
            None,
        )
    }

    fn readiness(&self, body: &Value, author: &str, image: &str) -> Result<Readiness> {
        let id = opaque_id(image, "urn:li:digitalmediaAsset:").ok_or("invalid_image")?;
        if body["id"] != id || body.get("owner").is_some_and(|owner| owner != author) {
            return Err("image_owner_mismatch");
        }
        if body.get("status").is_some_and(|s| s != "ALLOWED") {
            return Ok(Readiness::Failed);
        }
        let recipe = body["recipes"]
            .as_array()
            .and_then(|r| r.iter().find(|entry| entry["recipe"] == RECIPE))
            .ok_or("invalid_image_status")?;
        match recipe["status"].as_str() {
            Some("AVAILABLE") => Ok(Readiness::Ready),
            Some("NEW" | "WAITING_UPLOAD" | "PROCESSING" | "MUTATING") => Ok(Readiness::Pending),
            Some("CLIENT_ERROR" | "SERVER_ERROR" | "INCOMPLETE") => Ok(Readiness::Failed),
            _ => Err("invalid_image_status"),
        }
    }

    fn post(&self, author: &str, caption: &str, image: &str) -> ApiRequest {
        request(
            "POST",
            "/v2/ugcPosts",
            None,
            Some(json!({
                "author":author,"lifecycleState":"PUBLISHED",
                "specificContent":{(CONTENT):{"shareCommentary":{"text":caption},"shareMediaCategory":"IMAGE","media":[{"status":"READY","media":image}]}},
                "visibility":{"com.linkedin.ugc.MemberNetworkVisibility":"PUBLIC"}
            })),
        )
    }

    fn receipt(&self, headers: &HeaderMap) -> Option<String> {
        LinkedIn.receipt(headers)
    }

    fn readback(&self, post: &str) -> ApiRequest {
        request(
            "GET",
            &format!("/v2/ugcPosts/{}", urlencoding::encode(post)),
            None,
            None,
        )
    }

    fn feed_url(&self, post: &str) -> Option<String> {
        feed_url(post)
    }

    fn wire_caption(&self, caption: &str) -> String {
        caption.into()
    }

    fn readback_caption(
        &self,
        body: &Value,
        post: &str,
        author: &str,
        image: &str,
    ) -> Result<String> {
        let content = &body["specificContent"][CONTENT];
        if body["id"] != post
            || body["author"] != author
            || body["lifecycleState"] != "PUBLISHED"
            || content["shareMediaCategory"] != "IMAGE"
            || !content["media"].as_array().is_some_and(|media| {
                media.len() == 1 && media[0]["media"] == image && media[0]["status"] == "READY"
            })
        {
            return Err("readback_mismatch");
        }
        content["shareCommentary"]["text"]
            .as_str()
            .map(str::to_owned)
            .ok_or("readback_caption")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_publication_member_signed_upload_accepts_only_expected_headers_and_recipient() {
        let mut response = json!({"value":{"asset":"urn:li:digitalmediaAsset:abc","uploadMechanism":{
            (UPLOAD):{"uploadUrl":"https://www.linkedin.com/dms-uploads/abc?sig=opaque",
                      "headers":{"media-type-family":"STILLIMAGE","Content-Type":"application/octet-stream"}}
        }}});
        let upload = LinkedInMember.upload(&response).unwrap();
        assert!(matches!(upload.credential, UploadCredential::None));
        assert_eq!(
            LinkedInMember.upload_content_type("image/png"),
            "application/octet-stream"
        );
        assert_eq!(upload.headers.len(), 1);
        response["value"]["uploadMechanism"][UPLOAD]["headers"]["Authorization"] =
            json!("unexpected");
        assert!(LinkedInMember.upload(&response).is_err());
        response["value"]["uploadMechanism"][UPLOAD]["headers"] = json!({});
        response["value"]["uploadMechanism"][UPLOAD]["uploadUrl"] =
            json!("https://other.test/dms-uploads/abc");
        assert!(LinkedInMember.upload(&response).is_err());
    }

    #[test]
    fn image_publication_member_checks_exact_asset_recipe_and_post() {
        let author = "urn:li:person:abc-123";
        let asset = "urn:li:digitalmediaAsset:abc_456";
        let mut body = json!({"id":"abc_456","status":"ALLOWED","recipes":[{"recipe":RECIPE,"status":"AVAILABLE"}]});
        assert!(LinkedInMember.company(author));
        assert!(!LinkedInMember.company("urn:li:organization:42"));
        assert_eq!(
            LinkedInMember.readiness(&body, author, asset),
            Ok(Readiness::Ready)
        );
        assert!(
            LinkedInMember
                .readiness(&body, author, "urn:li:digitalmediaAsset:other")
                .is_err()
        );
        body["recipes"][0]["status"] = json!("PROCESSING");
        assert_eq!(
            LinkedInMember.readiness(&body, author, asset),
            Ok(Readiness::Pending)
        );
        body["recipes"][0]["recipe"] = json!("unrelated");
        assert!(LinkedInMember.readiness(&body, author, asset).is_err());
        let post = "urn:li:share:123";
        let caption = "literal [caption] #1";
        let mut body = LinkedInMember.post(author, caption, asset).body.unwrap();
        body["id"] = json!(post);
        assert!(LinkedInMember.verify(&body, post, author, caption, asset));
        assert!(!LinkedInMember.verify(
            &body,
            post,
            author,
            caption,
            "urn:li:digitalmediaAsset:other"
        ));
    }
}
