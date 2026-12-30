//! Sonos rooms and groups.

use crate::upnp::Device;
use crate::{Kind, Link, Room, Speaker, media::limit};
use anyhow::{Context, Result, bail};
use roxmltree::Document;
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct Sonos {
    /// Where each room of the group is described, in the order of [`Speaker::rooms`].
    pub places: Vec<String>,
}

struct Group {
    leader: String,
    /// Room and description address.
    rooms: Vec<(Room, String)>,
}

fn groups(xml: &str) -> Result<Vec<Group>> {
    let doc = Document::parse(xml)?;
    let mut all = Vec::new();
    for g in doc.descendants().filter(|n| n.tag_name().name() == "ZoneGroup") {
        let leader = g.attribute("Coordinator").unwrap_or("").to_owned();
        let mut rooms: Vec<(Room, String)> = g
            .children()
            // Hidden members are the second speaker of a stereo pair, surrounds and subwoofers.
            .filter(|m| m.tag_name().name() == "ZoneGroupMember" && m.attribute("Invisible") != Some("1"))
            .filter_map(|m| Some((Room { id: m.attribute("UUID")?.into(), name: m.attribute("ZoneName")?.into() }, m.attribute("Location")?.into())))
            .collect();
        rooms.sort_by_key(|(r, _)| r.id != leader);
        if rooms.first().is_some_and(|(r, _)| r.id == leader) {
            all.push(Group { leader, rooms });
        }
    }
    Ok(all)
}

/// Lists the whole household, asked from any one of its devices.
pub async fn household(dev: &Device) -> Result<Vec<Speaker>> {
    let r = dev.call("ZoneGroupTopology", "GetZoneGroupState", &[]).await?;
    let mut speakers = Vec::new();
    for g in groups(r.get("ZoneGroupState").context("no groups")?)? {
        let Ok(Some(mut d)) = Device::load(&g.rooms[0].1).await else { continue };
        let names: Vec<&str> = g.rooms.iter().map(|(r, _)| r.name.as_str()).collect();
        let name = names.join(" + ");
        let address = g.rooms[0].1.parse::<hyper::Uri>()?.host().and_then(|h| h.parse().ok()).context("no address")?;
        // The first generation of the system plays 16 bits.
        let bits = if d.generation == 1 { 16 } else { 24 };
        d.udn = g.leader.clone();
        d.sonos = Some(Sonos { places: g.rooms.iter().map(|(_, l)| l.clone()).collect() });
        speakers.push(Speaker {
            id: format!("sonos:{}", g.leader),
            name,
            model: d.model.clone(),
            kind: Kind::Sonos,
            address,
            limits: vec![limit("flac", 48_000, bits), limit("alac", 48_000, bits), limit("mp3", 48_000, 0), limit("aac", 48_000, 0), limit("vorbis", 48_000, 0), limit("pcm", 48_000, 16)],
            gapless: true,
            rooms: g.rooms.into_iter().map(|(r, _)| r).collect(),
            need: None,
            preferred: true,
            link: Link::Upnp(Arc::new(d)),
        });
    }
    if speakers.is_empty() {
        bail!("no Sonos rooms");
    }
    Ok(speakers)
}

pub async fn set_rooms(group: &Speaker, leader: &Device, all: &[Speaker], wanted: &[String]) -> Result<()> {
    if leader.sonos.is_none() {
        bail!("Only Sonos rooms can be grouped here.");
    }
    for s in all {
        let Link::Upnp(d) = &s.link else { continue };
        let Some(sonos) = &d.sonos else { continue };
        for (room, place) in s.rooms.iter().zip(&sonos.places) {
            let want = wanted.contains(&room.id) || room.id == leader.udn;
            let has = s.id == group.id;
            if want == has {
                continue;
            }
            let member = Device::load(place).await?.context("this room does not play music")?;
            if want {
                let uri = format!("x-rincon:{}", leader.udn);
                member.transport("SetAVTransportURI", &[("CurrentURI", &uri), ("CurrentURIMetaData", "")]).await?;
            } else {
                member.transport("BecomeCoordinatorOfStandaloneGroup", &[]).await?;
            }
        }
    }
    Ok(())
}

/// True when a description belongs to Sonos.
pub fn is_sonos(d: &Device) -> bool {
    d.maker.starts_with("Sonos") && d.services.contains_key("ZoneGroupTopology")
}


#[cfg(test)]
mod tests {
    #[test]
    fn reads_groups() {
        let g = super::groups(
            r#"<ZoneGroupState><ZoneGroups><ZoneGroup Coordinator="B" ID="B:1">
            <ZoneGroupMember UUID="A" Location="http://10.0.0.2:1400/xml/device_description.xml" ZoneName="Bath"/>
            <ZoneGroupMember UUID="B" Location="http://10.0.0.3:1400/xml/device_description.xml" ZoneName="Kitchen"/>
            <ZoneGroupMember UUID="C" Location="http://10.0.0.4:1400/xml/device_description.xml" ZoneName="Kitchen" Invisible="1"/>
            </ZoneGroup><ZoneGroup Coordinator="D"><ZoneGroupMember UUID="D" Location="http://10.0.0.5:1400/x" ZoneName="Boost" Invisible="1"/></ZoneGroup></ZoneGroups></ZoneGroupState>"#,
        )
        .unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].rooms.iter().map(|r| r.0.name.as_str()).collect::<Vec<_>>(), ["Kitchen", "Bath"]);
    }
}
