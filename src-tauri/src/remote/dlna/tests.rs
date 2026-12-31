use std::net::IpAddr;
use std::time::Duration;

use url::Url;

use super::fake::FakeRenderer;
use super::link::{DlnaItem, REFUSED, didl, format_time, parse_time};
use super::soap::Soap;
use super::*;
use crate::audio::queue::Repeat;
use crate::remote::lan::LanLink;
use crate::remote::types::RemoteCommand;

fn soap() -> Soap {
    Soap::new(reqwest::Client::new(), Duration::from_secs(2))
}

async fn device(fake: &FakeRenderer) -> DlnaDevice {
    describe(&reqwest::Client::new(), &soap(), &fake.location()).await.expect("described")
}

fn item(key: &str, original: Option<&str>) -> DlnaItem {
    DlnaItem {
        rating_key: key.into(),
        original: original.map(|m| (format!("http://server.test/library/parts/{key}/file?X-Plex-Token=t"), m.to_string())),
        transcode: Some(format!("http://server.test/music/:/transcode/universal/start.mp3?path=%2Flibrary%2Fmetadata%2F{key}&X-Plex-Token=t")),
        title: format!("Song {key}"),
        artist: "Rue & Ellis".into(),
        album: "Late".into(),
        image: None,
        duration_ms: 200_000,
    }
}

#[test]
fn search_answers_point_only_at_the_device_that_answered() {
    let me: IpAddr = "127.0.0.1".parse().unwrap();
    let ans = "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nLocation: http://127.0.0.1:49152/desc.xml\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n";
    assert_eq!(answer_location(ans, me).unwrap().as_str(), "http://127.0.0.1:49152/desc.xml");
    let elsewhere = ans.replace("127.0.0.1:49152", "198.51.100.7:80");
    assert_eq!(answer_location(&elsewhere, me), None, "a device can't send Platter to another host");
    assert_eq!(answer_location(&ans.replace("http://", "https://"), me), None);
    assert_eq!(answer_location("NOTIFY * HTTP/1.1\r\nLOCATION: http://127.0.0.1/x\r\n\r\n", me), None);
    assert!(search_request().contains("ST: urn:schemas-upnp-org:device:MediaRenderer:1"));
}

#[test]
fn descriptions_and_formats_are_read() {
    let loc = Url::parse("http://127.0.0.1:1400/xml/device.xml").unwrap();
    let xml = r#"<root><URLBase>http://127.0.0.1:1400/</URLBase><device><deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
        <friendlyName>Kitchen &amp; Den</friendlyName><modelName>Smart TV</modelName><UDN>uuid:abc</UDN><serviceList>
        <service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>MediaRenderer/AVTransport/Control</controlURL></service>
        <service><serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType><controlURL>/rc</controlURL></service>
        </serviceList></device></root>"#;
    let d = parse_description(xml, &loc).unwrap();
    assert_eq!((d.id.as_str(), d.name.as_str()), ("dlna:abc", "Kitchen & Den"));
    assert_eq!(d.av_transport.control.as_str(), "http://127.0.0.1:1400/MediaRenderer/AVTransport/Control");
    assert!(d.connection.is_none() && d.rendering.is_some());
    assert_eq!(d.player().kind, crate::remote::types::PlayerKind::Tv);
    assert_eq!(d.player().via, crate::remote::types::PlayerVia::Dlna);
    // A media server (not a renderer) isn't listed.
    assert!(parse_description(&xml.replace("MediaRenderer:1", "MediaServer:1"), &loc).is_none());
    // Control URLs on another host are refused.
    assert!(parse_description(&xml.replace("MediaRenderer/AVTransport/Control", "http://198.51.100.7/c"), &loc).is_none());

    assert_eq!(sink_types("http-get:*:audio/mpeg:*,http-get:*:AUDIO/X-FLAC:DLNA.ORG_PN=X,rtsp:*:audio/l16:*,http-get:*:*:*"), ["audio/mpeg", "audio/x-flac"]);
    let mut d = d;
    d.sinks = sink_types("http-get:*:audio/x-flac:*");
    assert!(d.takes("audio/flac") && !d.takes("audio/mpeg"));
    d.sinks.clear();
    assert!(d.takes("audio/mpeg") && !d.takes("audio/flac"), "a renderer that didn't say gets MP3");
}

#[test]
fn times_and_metadata() {
    assert_eq!(parse_time("0:03:21"), Some(201_000));
    assert_eq!(parse_time("1:00:00.500"), Some(3_600_500));
    assert_eq!(parse_time("NOT_IMPLEMENTED"), None);
    assert_eq!(format_time(201_000), "0:03:21");
    let d = didl(&item("7", None), "http://x/a?b=1&c=2", "audio/mpeg");
    assert!(d.contains("<dc:title>Song 7</dc:title>") && d.contains("Rue &amp; Ellis") && d.contains("b=1&amp;c=2"));
    assert!(d.contains("protocolInfo=\"http-get:*:audio/mpeg:*\"") && d.contains("duration=\"0:03:20.000\""));
}

#[tokio::test]
async fn a_renderer_is_described_with_what_it_plays() {
    let fake = FakeRenderer::start().await;
    let d = device(&fake).await;
    assert_eq!((d.id.as_str(), d.name.as_str(), d.model.as_deref()), ("dlna:1234-abcd", "Den Receiver", Some("AV-100")));
    assert_eq!(d.sinks, ["audio/mpeg", "audio/x-flac"]);
    let found = Ssdp::fixed(reqwest::Client::new(), vec![fake.location(), fake.location()]).renderers().await;
    assert_eq!(found.len(), 1, "one entry per device");
}

#[tokio::test]
async fn plays_the_original_seeks_to_the_position_and_takes_controls() {
    let fake = FakeRenderer::start().await;
    let d = device(&fake).await;
    let link = DlnaLink::start(d, vec![item("1", Some("audio/flac")), item("2", None)], 0, 61_000, Repeat::Off, soap()).await.unwrap();
    {
        let s = fake.state.lock();
        assert!(s.uri.contains("/library/parts/1/"), "the original file");
        assert!(s.meta.contains(":audio/flac:"));
        assert_eq!(s.seeks, ["0:01:01"]);
    }
    fake.at(62_000);
    let t = link.poll().await.unwrap().unwrap();
    assert_eq!((t.state.as_str(), t.time_ms, t.rating_key.as_deref(), t.volume), ("playing", 62_000, Some("1"), Some(30)));
    link.command(&RemoteCommand::Pause).await.unwrap();
    assert_eq!(link.poll().await.unwrap().unwrap().state, "paused");
    link.command(&RemoteCommand::Volume { volume: 0.55 }).await.unwrap();
    assert_eq!(fake.state.lock().volume, 55);
    link.command(&RemoteCommand::Seek { position_ms: 90_000 }).await.unwrap();
    link.command(&RemoteCommand::Next).await.unwrap();
    assert!(fake.state.lock().uri.contains("transcode"), "song 2 has only the transcode");
    assert_eq!(link.index(), 1);
    assert!(link.command(&RemoteCommand::Next).await.is_err(), "the end of the queue");
    assert!(link.command(&RemoteCommand::Shuffle { on: true }).await.is_err());
    link.leave(true).await;
    assert_eq!(fake.actions().last().map(String::as_str), Some("Stop"));
}

#[tokio::test]
async fn the_next_song_follows_when_one_ends_and_the_queue_end_stops() {
    let fake = FakeRenderer::start().await;
    let d = device(&fake).await;
    let link = DlnaLink::start(d, vec![item("1", None), item("2", None)], 0, 0, Repeat::Off, soap()).await.unwrap();
    fake.at(150_000);
    assert_eq!(link.poll().await.unwrap().unwrap().state, "playing");
    fake.at(199_000);
    link.poll().await.unwrap();
    fake.finish_song();
    let t = link.poll().await.unwrap().unwrap();
    assert_eq!((t.state.as_str(), t.rating_key.as_deref()), ("buffering", Some("2")));
    assert!(fake.state.lock().meta.contains("Song 2"));
    // Repeat one plays song 2 again when it ends.
    link.command(&RemoteCommand::Repeat { mode: Repeat::One }).await.unwrap();
    fake.at(199_000);
    link.poll().await.unwrap();
    fake.finish_song();
    assert_eq!(link.poll().await.unwrap().unwrap().rating_key.as_deref(), Some("2"));
    // Off at the last song: it stops, and the service takes playback back.
    link.command(&RemoteCommand::Repeat { mode: Repeat::Off }).await.unwrap();
    fake.at(199_000);
    link.poll().await.unwrap();
    fake.finish_song();
    assert_eq!(link.poll().await.unwrap().unwrap().state, "stopped");
}

#[tokio::test]
async fn stopped_midway_or_taken_over_is_handed_back() {
    let fake = FakeRenderer::start().await;
    let d = device(&fake).await;
    let link = DlnaLink::start(d, vec![item("1", None), item("2", None)], 0, 0, Repeat::Off, soap()).await.unwrap();
    fake.at(30_000);
    link.poll().await.unwrap();
    fake.state.lock().transport = "STOPPED".into();
    assert_eq!(link.poll().await.unwrap().unwrap().state, "stopped", "stopped with the remote: not the next song");
    // Another app put its own stream on.
    {
        let mut s = fake.state.lock();
        s.uri = "http://198.51.100.9/other.mp3".into();
        s.transport = "PLAYING".into();
    }
    assert_eq!(link.poll().await.unwrap(), None);
}

#[tokio::test]
async fn a_refused_format_falls_back_to_the_transcode() {
    let fake = FakeRenderer::start().await;
    fake.state.lock().refuse = vec!["audio/flac".into()];
    let d = device(&fake).await;
    DlnaLink::start(d, vec![item("1", Some("audio/flac"))], 0, 0, Repeat::Off, soap()).await.unwrap();
    let s = fake.state.lock();
    assert!(s.uri.contains("transcode"));
    assert_eq!(s.actions.iter().filter(|a| *a == "SetAVTransportURI").count(), 2);
}

#[tokio::test]
async fn a_renderer_that_refuses_everything_says_so() {
    let fake = FakeRenderer::start().await;
    fake.state.lock().refuse = vec!["audio/flac".into(), "audio/mpeg".into()];
    let d = device(&fake).await;
    let e = DlnaLink::start(d, vec![item("1", Some("audio/flac"))], 0, 0, Repeat::Off, soap()).await.unwrap_err();
    assert_eq!(e.to_string(), format!("invalid: {REFUSED}"));
    assert!(!fake.state.lock().actions.contains(&"Play".to_string()));
}

#[tokio::test]
async fn a_renderer_that_goes_away_fails_its_polls() {
    let fake = FakeRenderer::start().await;
    let d = device(&fake).await;
    let link = DlnaLink::start(d, vec![item("1", None)], 0, 0, Repeat::Off, soap()).await.unwrap();
    fake.vanish();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(matches!(link.poll().await, Err(crate::error::AppError::Network(_))));
}

#[test]
fn the_plan_offers_the_original_only_in_formats_the_renderer_takes() {
    use crate::remote::service::ServerCtx;
    let server = ServerCtx { base: Url::parse("http://127.0.0.1:32400").unwrap(), token: Token::new("server-token").unwrap(), machine_id: "m1".into() };
    let token = Token::new("transient").unwrap();
    let mut flac = crate::audio::testutil::track("10", "Rue", "/library/parts/10/file.flac");
    flac.codec = Some("flac".into());
    flac.container = Some("flac".into());
    let mut alac = crate::audio::testutil::track("11", "Rue", "/library/parts/11/file.m4a");
    alac.codec = Some("alac".into());
    let mut dev = parse_description(
        "<root><device><deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType><UDN>uuid:x</UDN><serviceList><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>/c</controlURL></service></serviceList></device></root>",
        &Url::parse("http://127.0.0.1:1/d.xml").unwrap(),
    )
    .unwrap();
    dev.sinks = vec!["audio/x-flac".into(), "audio/mpeg".into()];
    let items = plan(&server, &token, "me", &dev, &[flac.clone(), alac]);
    let (url, mime) = items[0].original.clone().unwrap();
    assert!(url.contains("/library/parts/10/file.flac") && url.contains("X-Plex-Token=transient"));
    assert_eq!(mime, "audio/flac");
    assert!(items[1].original.is_none(), "Apple Lossless goes through the transcoder");
    assert!(items[1].transcode.as_deref().unwrap().contains("start.mp3"));
    dev.sinks = vec!["audio/mpeg".into()];
    assert!(plan(&server, &token, "me", &dev, &[flac])[0].original.is_none(), "no FLAC on this renderer");
}

// ---- Sonos rooms --------------------------------------------------------------

/// A made-up Sonos system: Kitchen on its own, Den a stereo pair, Lounge a
/// soundbar with a sub and two surrounds, and Porch grouped with Patio. A
/// bridge plays nothing. (Room names and ids are invented.)
const LAYOUT: &str = r#"<ZoneGroupState><ZoneGroups>
<ZoneGroup Coordinator="RINCON_0000000000A101400" ID="RINCON_0000000000A101400:1">
  <ZoneGroupMember UUID="RINCON_0000000000A101400" Location="http://10.0.0.11:1400/xml/device_description.xml" ZoneName="Kitchen"/>
</ZoneGroup>
<ZoneGroup Coordinator="RINCON_0000000000B101400" ID="RINCON_0000000000B101400:2">
  <ZoneGroupMember UUID="RINCON_0000000000B101400" Location="http://10.0.0.12:1400/xml/device_description.xml" ZoneName="Den" ChannelMapSet="RINCON_0000000000B101400:LF,LF;RINCON_0000000000B201400:RF,RF"/>
  <ZoneGroupMember UUID="RINCON_0000000000B201400" Location="http://10.0.0.13:1400/xml/device_description.xml" ZoneName="Den" Invisible="1"/>
</ZoneGroup>
<ZoneGroup Coordinator="RINCON_0000000000C101400" ID="RINCON_0000000000C101400:3">
  <ZoneGroupMember UUID="RINCON_0000000000C101400" Location="http://10.0.0.14:1400/xml/device_description.xml" ZoneName="Lounge">
    <Satellite UUID="RINCON_0000000000C201400" Location="http://10.0.0.15:1400/xml/device_description.xml" ZoneName="Lounge" Invisible="1"/>
    <Satellite UUID="RINCON_0000000000C301400" Location="http://10.0.0.16:1400/xml/device_description.xml" ZoneName="Lounge" Invisible="1"/>
    <Satellite UUID="RINCON_0000000000C401400" Location="http://10.0.0.17:1400/xml/device_description.xml" ZoneName="Lounge" Invisible="1"/>
  </ZoneGroupMember>
</ZoneGroup>
<ZoneGroup Coordinator="RINCON_0000000000D101400" ID="RINCON_0000000000D101400:4">
  <ZoneGroupMember UUID="RINCON_0000000000D101400" Location="http://10.0.0.18:1400/xml/device_description.xml" ZoneName="Porch"/>
  <ZoneGroupMember UUID="RINCON_0000000000E101400" Location="http://10.0.0.19:1400/xml/device_description.xml" ZoneName="Patio &amp; Grill"/>
</ZoneGroup>
<ZoneGroup Coordinator="RINCON_0000000000F101400" ID="RINCON_0000000000F101400:5">
  <ZoneGroupMember UUID="RINCON_0000000000F101400" Location="http://10.0.0.20:1400/xml/device_description.xml" ZoneName="BRIDGE" Invisible="1" IsZoneBridge="1"/>
</ZoneGroup>
</ZoneGroups><VanishedDevices/></ZoneGroupState>"#;

/// Every speaker of [`LAYOUT`] that answers the search (one surround and the
/// bridge don't), plus a TV that isn't a Sonos.
async fn sonos_system(layout: Option<&str>) -> Vec<FakeRenderer> {
    let mut out = Vec::new();
    for (udn, room, model) in [
        ("RINCON_0000000000A101400", "Kitchen", "Sonos Era 100"),
        ("RINCON_0000000000B101400", "Den", "Sonos One SL"),
        ("RINCON_0000000000B201400", "Den", "Sonos One SL"),
        ("RINCON_0000000000C101400", "Lounge", "Sonos Beam"),
        ("RINCON_0000000000C201400", "Lounge", "Sonos Sub Mini"),
        ("RINCON_0000000000C301400", "Lounge", "Sonos One SL"),
        ("RINCON_0000000000D101400", "Porch", "Sonos Five"),
        ("RINCON_0000000000E101400", "Patio & Grill", "Sonos Era 300"),
    ] {
        out.push(FakeRenderer::sonos(udn, &room.replace('&', "&amp;"), model, layout).await);
    }
    let tv = FakeRenderer::start().await;
    tv.state.lock().description = Some(
        r#"<?xml version="1.0"?><root xmlns="urn:schemas-upnp-org:device-1-0"><device><deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
<friendlyName>55" Living Room TV</friendlyName><manufacturer>Samsung Electronics</manufacturer><modelDescription>Samsung TV DMR</modelDescription>
<modelName>QN55XX00ABCDEF</modelName><UDN>uuid:00000000-0000-1000-8000-0000000000aa</UDN><serviceList>
<service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>/av</controlURL></service>
<service><serviceType>urn:schemas-upnp-org:service:ConnectionManager:1</serviceType><controlURL>/cm</controlURL></service>
</serviceList></device></root>"#
            .into(),
    );
    out.push(tv);
    out
}

fn source(fakes: &[FakeRenderer]) -> Ssdp {
    Ssdp::fixed(reqwest::Client::new(), fakes.iter().map(FakeRenderer::location).collect())
}

fn rows(devs: &[DlnaDevice]) -> Vec<(String, String, crate::remote::types::PlayerKind)> {
    let mut v: Vec<_> = devs.iter().map(|d| d.player()).map(|p| (p.name, p.product, p.kind)).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

#[tokio::test]
async fn sonos_speakers_show_one_row_per_room_or_group_by_room_name() {
    use crate::remote::types::PlayerKind::{Group, Speaker, Tv};
    let fakes = sonos_system(Some(LAYOUT)).await;
    let devs = source(&fakes).renderers().await;
    let s = |a: &str, b: &str, k| (a.to_string(), b.to_string(), k);
    assert_eq!(
        rows(&devs),
        [
            s("55\" Living Room TV", "Samsung TV", Tv),
            s("Den", "Sonos One SL stereo pair", Speaker),
            s("Kitchen", "Sonos Era 100", Speaker),
            s("Lounge", "Sonos Beam with surround", Speaker),
            s("Porch + Patio & Grill", "2 Sonos rooms together", Group),
        ]
    );
    // Each row plays on the speaker that runs its set.
    let id = |name: &str| devs.iter().find(|d| d.name == name).unwrap().id.clone();
    assert_eq!(id("Den"), "dlna:RINCON_0000000000B101400");
    assert_eq!(id("Lounge"), "dlna:RINCON_0000000000C101400");
    assert_eq!(id("Porch + Patio & Grill"), "dlna:RINCON_0000000000D101400");
    // The other speakers of a set go with its row, found or not.
    let den = devs.iter().find(|d| d.name == "Den").unwrap();
    assert_eq!(den.udns(), ["RINCON_0000000000B101400", "RINCON_0000000000B201400"]);
    let lounge = devs.iter().find(|d| d.name == "Lounge").unwrap();
    assert_eq!(lounge.udns().len(), 4, "the surround that didn't answer is folded in too");
    assert_eq!(lounge.hardware()[0], "0000000000C1");
    // No row shows an address or an id.
    for p in devs.iter().map(DlnaDevice::player) {
        for text in [&p.name, &p.product] {
            assert!(!text.contains("10.0.0.") && !text.contains("RINCON") && !text.contains("QN55"), "{text}");
        }
    }
    // The renderer's own format list, not the media server's beside it.
    assert!(den.takes("audio/flac"));
}

#[tokio::test]
async fn without_the_layout_sonos_speakers_still_show_once_per_room() {
    let fakes = sonos_system(None).await;
    let devs = source(&fakes).renderers().await;
    let mut names: Vec<_> = devs.iter().map(|d| d.name.clone()).collect();
    names.sort();
    assert_eq!(names, ["55\" Living Room TV", "Den", "Kitchen", "Lounge", "Patio & Grill", "Porch"]);
    let den = devs.iter().find(|d| d.name == "Den").unwrap();
    assert_eq!(den.player().product, "Sonos One SL stereo pair");
    assert_eq!(den.udns().len(), 2);
}

#[tokio::test]
async fn a_group_whose_lead_speaker_is_missing_has_no_row_until_it_answers() {
    // Porch runs the Porch + Patio group but doesn't answer the search;
    // Patio can't play on its own while grouped.
    let fakes: Vec<FakeRenderer> = vec![FakeRenderer::sonos("RINCON_0000000000E101400", "Patio", "Sonos Era 300", Some(LAYOUT)).await];
    assert!(source(&fakes).renderers().await.is_empty());
}

#[tokio::test]
async fn without_the_layout_a_room_plays_on_its_soundbar_not_its_sub() {
    // The sub has the lowest id here.
    let mut fakes = Vec::new();
    for (udn, model) in [("RINCON_00000000000101400", "Sonos Sub Mini"), ("RINCON_00000000000201400", "Sonos One SL"), ("RINCON_00000000000301400", "Sonos Beam")] {
        fakes.push(FakeRenderer::sonos(udn, "Lounge", model, None).await);
    }
    let devs = source(&fakes).renderers().await;
    assert_eq!(devs.len(), 1);
    assert_eq!(devs[0].udn(), "RINCON_00000000000301400");
    assert_eq!(devs[0].player().product, "Sonos Beam with surround");
}

#[tokio::test]
async fn the_last_layout_is_used_when_no_speaker_answers_for_it() {
    let fakes = sonos_system(Some(LAYOUT)).await;
    let src = source(&fakes);
    let first = rows(&src.renderers().await);
    for f in &fakes {
        f.state.lock().zone_state = None;
    }
    assert_eq!(rows(&src.renderers().await), first);
    // Turned off and on: forgotten.
    src.stop();
    assert!(rows(&src.renderers().await).len() > first.len());
}

#[tokio::test]
async fn a_kept_layout_still_goes_stale_while_the_list_refreshes() {
    let fakes = sonos_system(Some(LAYOUT)).await;
    let src = source(&fakes).with_layout_ttl(Duration::from_millis(700));
    let first = rows(&src.renderers().await);
    for f in &fakes {
        f.state.lock().zone_state = None;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(rows(&src.renderers().await), first);
    // Refreshing didn't renew it: past its time, the rooms show one by one.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(rows(&src.renderers().await).len() > first.len());
}

#[tokio::test]
async fn two_sonos_systems_on_one_network_both_get_their_layout() {
    let one = r#"<ZoneGroupState><ZoneGroups><ZoneGroup Coordinator="RINCON_0000000000A101400" ID="a:1"><ZoneGroupMember UUID="RINCON_0000000000A101400" ZoneName="Kitchen"/></ZoneGroup></ZoneGroups></ZoneGroupState>"#;
    let two = r#"<ZoneGroupState><ZoneGroups><ZoneGroup Coordinator="RINCON_0000000000B101400" ID="b:1"><ZoneGroupMember UUID="RINCON_0000000000B101400" ZoneName="Den" ChannelMapSet="RINCON_0000000000B101400:LF,LF;RINCON_0000000000B201400:RF,RF"/><ZoneGroupMember UUID="RINCON_0000000000B201400" ZoneName="Den" Invisible="1"/></ZoneGroup></ZoneGroups></ZoneGroupState>"#;
    let fakes = vec![
        FakeRenderer::sonos("RINCON_0000000000A101400", "Kitchen", "Sonos Era 100", Some(one)).await,
        FakeRenderer::sonos("RINCON_0000000000B201400", "Den", "Sonos One SL", Some(two)).await,
        FakeRenderer::sonos("RINCON_0000000000B101400", "Den", "Sonos One SL", Some(two)).await,
    ];
    let devs = source(&fakes).renderers().await;
    let den = devs.iter().find(|d| d.name == "Den").unwrap();
    assert_eq!(den.udn(), "RINCON_0000000000B101400", "the left speaker runs the pair, whichever answered first");
    assert_eq!(devs.len(), 2);
}

#[test]
fn a_speaker_with_a_sub_says_so() {
    let loc = Url::parse("http://127.0.0.1:1400/xml/device_description.xml").unwrap();
    let dev = |udn: &str, model: &str| parse_description(&super::fake::sonos_description(udn, "Study", model), &loc).unwrap();
    let layout = r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_0000000000A101400" ID="a:1">
      <ZoneGroupMember UUID="RINCON_0000000000A101400" ZoneName="Study" ChannelMapSet="RINCON_0000000000A101400:LF,RF;RINCON_0000000000A201400:SW,SW"/>
      <ZoneGroupMember UUID="RINCON_0000000000A201400" ZoneName="Study" Invisible="1"/></ZoneGroup></ZoneGroups>"#;
    let devs = sonos::arrange(vec![dev("RINCON_0000000000A101400", "Sonos Five"), dev("RINCON_0000000000A201400", "Sonos Sub")], &sonos::parse_groups(layout));
    assert_eq!(devs.len(), 1);
    assert_eq!((devs[0].name.as_str(), devs[0].player().product.as_str()), ("Study", "Sonos Five with Sub"));
}

#[tokio::test]
async fn grouped_rooms_turn_up_and_down_together() {
    let fakes = sonos_system(Some(LAYOUT)).await;
    let devs = source(&fakes).renderers().await;
    let porch = devs.iter().find(|d| d.name.starts_with("Porch")).unwrap().clone();
    let fake = fakes.iter().find(|f| f.state.lock().description.as_deref().is_some_and(|d| d.contains("RINCON_0000000000D101400"))).unwrap();
    let link = DlnaLink::start(porch, vec![item("1", None)], 0, 0, Repeat::Off, soap()).await.unwrap();
    assert_eq!(link.poll().await.unwrap().unwrap().volume, Some(20), "the group's volume");
    link.command(&RemoteCommand::Volume { volume: 0.5 }).await.unwrap();
    assert_eq!(fake.state.lock().group_volume, 50);
    assert!(fake.actions().contains(&"SetGroupVolume".to_string()));
    assert!(!fake.actions().contains(&"SetVolume".to_string()));
    // A room on its own keeps its own volume.
    let kitchen = devs.iter().find(|d| d.name == "Kitchen").unwrap().clone();
    let link = DlnaLink::start(kitchen, vec![item("1", None)], 0, 0, Repeat::Off, soap()).await.unwrap();
    link.command(&RemoteCommand::Volume { volume: 0.4 }).await.unwrap();
    let kfake = fakes.iter().find(|f| f.state.lock().description.as_deref().is_some_and(|d| d.contains("RINCON_0000000000A101400"))).unwrap();
    assert_eq!(kfake.state.lock().volume, 40);
}

#[test]
fn layouts_are_read_from_old_and_new_systems() {
    let g = sonos::parse_groups(LAYOUT);
    assert_eq!(g.len(), 5);
    assert_eq!(g[1].zones.iter().filter(|z| z.invisible).count(), 1);
    assert_eq!(g[2].zones.iter().filter(|z| z.satellite).count(), 3);
    assert_eq!(g[3].zones[1].room, "Patio & Grill");
    // Older systems leave out the ZoneGroups wrapper.
    let old = LAYOUT.replace("<ZoneGroups>", "").replace("</ZoneGroups>", "");
    assert_eq!(sonos::parse_groups(&old), g);
    assert!(sonos::parse_groups("<ZoneGroupState/>").is_empty());
    assert_eq!(sonos::hardware("RINCON_0000000000A101400").as_deref(), Some("0000000000A1"));
    assert_eq!(sonos::hardware("1234-abcd"), None);
}

// ---- Speakers found over Bonjour ----------------------------------------------

struct FixedHints(Vec<IpAddr>);

#[async_trait::async_trait]
impl Hints for FixedHints {
    async fn hosts(&self) -> Vec<IpAddr> {
        self.0.clone()
    }
}

#[tokio::test]
async fn a_speaker_announced_over_bonjour_is_read_where_sonos_keeps_its_description() {
    // The phone's search finds nothing; Bonjour says a Sonos is at this address.
    let layout = r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_0000000000A101400" ID="a:1"><ZoneGroupMember UUID="RINCON_0000000000A101400" ZoneName="Kitchen"/></ZoneGroup></ZoneGroups>"#;
    let fake = FakeRenderer::sonos("RINCON_0000000000A101400", "Kitchen", "Sonos Era 100", Some(layout)).await;
    let src = Ssdp::fixed(reqwest::Client::new(), Vec::new())
        .with_hints(std::sync::Arc::new(FixedHints(vec![fake.addr.ip()])))
        .with_hint_port(fake.addr.port());
    let devs = src.renderers().await;
    assert_eq!(devs.len(), 1);
    assert_eq!((devs[0].name.as_str(), devs[0].player().product.as_str()), ("Kitchen", "Sonos Era 100"));
}

#[test]
fn hinted_speakers_the_search_already_found_are_read_once() {
    let found = vec![Url::parse("http://10.0.0.11:1400/xml/device_description.xml").unwrap()];
    let hosts: Vec<IpAddr> = vec!["10.0.0.11".parse().unwrap(), "10.0.0.12".parse().unwrap(), "fe80::1".parse().unwrap()];
    let all: Vec<String> = with_hinted(found, &hosts, SONOS_PORT).into_iter().map(String::from).collect();
    assert_eq!(
        all,
        [
            "http://10.0.0.11:1400/xml/device_description.xml",
            "http://10.0.0.12:1400/xml/device_description.xml",
            "http://[fe80::1]:1400/xml/device_description.xml"
        ]
    );
}

#[test]
fn a_soundbar_with_only_a_sub_says_so() {
    let loc = Url::parse("http://127.0.0.1:1400/xml/device_description.xml").unwrap();
    let dev = |udn: &str, model: &str| parse_description(&super::fake::sonos_description(udn, "Lounge", model), &loc).unwrap();
    let layout = r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_0000000000C101400" ID="c:1">
      <ZoneGroupMember UUID="RINCON_0000000000C101400" ZoneName="Lounge" HTSatChanMapSet="RINCON_0000000000C101400:LF,RF;RINCON_0000000000C201400:SW">
        <Satellite UUID="RINCON_0000000000C201400" ZoneName="Lounge" Invisible="1"/>
      </ZoneGroupMember></ZoneGroup></ZoneGroups>"#;
    let devs = sonos::arrange(vec![dev("RINCON_0000000000C101400", "Sonos Beam"), dev("RINCON_0000000000C201400", "Sonos Sub Mini")], &sonos::parse_groups(layout));
    assert_eq!(devs.len(), 1);
    assert_eq!(devs[0].player().product, "Sonos Beam with Sub");
}

#[test]
fn a_partial_layout_keeps_the_other_systems_last_groups() {
    let g = sonos::parse_groups(LAYOUT);
    let old: Vec<(u8, sonos::Group)> = g.iter().cloned().map(|x| (0, x)).collect();
    let merged = sonos::merge_layouts(vec![(1, g[0].clone())], old.clone());
    assert_eq!(merged.len(), g.len());
    assert_eq!(merged[0], (1, g[0].clone()));
    // The groups kept from before keep their old time.
    assert!(merged[1..].iter().all(|(at, _)| *at == 0));
    // A fresh answer wins over the cached groups it covers.
    let mut moved = g[1].clone();
    moved.zones.push(g[0].zones[0].clone());
    let merged: Vec<sonos::Group> =
        sonos::merge_layouts(vec![(1, moved.clone())], old).into_iter().map(|(_, x)| x).collect();
    assert!(merged.contains(&moved) && !merged.contains(&g[0]) && !merged.contains(&g[1]));
}

#[test]
fn hints_only_point_at_this_network() {
    // 10.x, 172.16-31.x and the 192 private range all count.
    let private_c = std::net::Ipv4Addr::new(192, 168, 1, 20).to_string();
    for ok in ["10.0.0.11", "172.16.4.2", private_c.as_str(), "169.254.3.4"] {
        assert!(hint_allowed(&ok.parse().unwrap()), "{ok}");
    }
    for bad in ["8.8.8.8", "127.0.0.1", "fe80::1", "2001:db8::1"] {
        assert!(!hint_allowed(&bad.parse().unwrap()), "{bad}");
    }
}

#[tokio::test]
async fn without_the_layout_a_pair_with_a_sub_is_still_a_pair() {
    let mut fakes = Vec::new();
    for (udn, model) in [("RINCON_00000000000101400", "Sonos Sub"), ("RINCON_00000000000201400", "Sonos Five"), ("RINCON_00000000000301400", "Sonos Five")] {
        fakes.push(FakeRenderer::sonos(udn, "Study", model, None).await);
    }
    let devs = source(&fakes).renderers().await;
    assert_eq!(devs.len(), 1);
    assert_eq!(devs[0].player().product, "Sonos Five stereo pair");
}
