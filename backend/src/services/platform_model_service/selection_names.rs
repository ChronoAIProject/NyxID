//! Display names for a batch of saved choices inside an existing aggregation.
//! As in authorized_model, require the personal flag, a live person, an
//! active model and current entitlements. Never project routing metadata.
use super::*;
use crate::models::org_membership::{self, OrgRole};
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct Names {
    models: Vec<Name>,
    groups: HashSet<String>,
    owners: HashSet<String>,
}

#[derive(Deserialize)]
struct Name {
    public_id: String,
    display_name: String,
    entitlements: Entitlements,
}

impl Names {
    pub(crate) fn get(&self, person: &str, id: &str) -> Option<&str> {
        let model = self.models.iter().find(|m| m.public_id == id)?;
        (policy_reason(person, &self.owners, &self.groups, &model.entitlements) == "allowed")
            .then_some(model.display_name.as_str())
    }
}

// Only resolve memberships if at least one selection matches a platform model.
// Group the matches first so every selection uses the same subjects.
pub(crate) fn lookup(person: &str, choices: &str) -> Document {
    let roles: Vec<_> = OrgRole::ALL
        .iter()
        .filter(|r| r.can_proxy())
        .map(OrgRole::as_str)
        .collect();
    doc! {"$lookup":{
        "from": COLLECTION_NAME, "localField":choices, "foreignField":"public_id", "as":"names",
        "pipeline":[
            {"$match":{"enabled":true,"lifecycle":"active"}},
            {"$project":{"public_id":1,"display_name":1,"entitlements":1,"_id":0}},
            {"$group":{"_id":null,"models":{"$push":"$$ROOT"}}},
            {"$lookup":{"from":USERS,"as":"actor","pipeline":[
                {"$match":{"_id":person,"is_active":true,"user_type":{"$in":["person",null]}}},
                {"$project":{"group_ids":1}}
            ]}},
            {"$unwind":"$actor"},
            {"$lookup":{"from":GROUPS,"localField":"actor.group_ids","foreignField":"_id",
                "pipeline":[{"$project":{"_id":1}}],"as":"groups"}},
            {"$lookup":{"from":org_membership::COLLECTION_NAME,"as":"memberships","pipeline":[
                {"$match":{"member_user_id":person,"revoked_at":null,"role":{"$in":roles}}},
                {"$project":{"org_user_id":1}}
            ]}},
            {"$lookup":{"from":USERS,"localField":"memberships.org_user_id","foreignField":"_id",
                "pipeline":[{"$match":{"user_type":"org","is_active":true}},{"$project":{"_id":1}}],
                "as":"owners"}},
            {"$project":{"models":1,"groups":"$groups._id","owners":"$owners._id"}}
        ]
    }}
}
