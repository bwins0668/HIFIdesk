use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::db::Database;
use crate::error::AppError;
use crate::models::CatalogSection;
use crate::site::{
    build_new_release_notice, detect_auth_redirect, mask_phone, parse_album_detail,
    parse_audition_tracks, parse_catalog_page, parse_login_form, parse_member_status,
    CatalogQuery, SiteCookieJar, SiteRules, SiteService,
};

const LOGIN_HTML: &str = r#"<!doctype html>
<html><body>
  <form method="post" action="/user/?action=login">
    <input type="hidden" name="csrf" value="tok_abc123xyz" />
    <input type="hidden" name="action" value="login" />
    <input type="text" name="user_login" />
    <input type="password" name="user_pass" />
    <input type="checkbox" name="remember" value="1" />
    <button type="submit">登录</button>
  </form>
</body></html>"#;

const SEARCH_HTML: &str = r#"<!doctype html>
<html><body>
  <div class="artist-summary">
    <img src="/uploads/artists/karajan.jpg" />
    <h2 class="artist-name">Herbert von Karajan</h2>
    <span class="album-count">共 48 张专辑</span>
    <p class="artist-bio">柏林爱乐乐团传奇指挥大师。</p>
  </div>
  <div class="tuijian_row" id="album-grid">
    <a class="tuijian_item img-badge-box" href="/show/?id=alb_9001">
      <img class="imgin" src="/uploads/covers/9001.jpg" />
      <img class="am_biaoshi" src="/static/hires.png" />
      <div class="zhuanji_title"><span class="vipzs">专享</span>贝多芬第九交响曲 (1963)</div>
      <div class="zhuanji_zz">Herbert von Karajan</div>
      <div class="felx_b"><div class="buhuanhang"><span class="bm">DSD64</span></div></div>
    </a>
    <a class="tuijian_item img-badge-box" href="/show/?id=alb_9002">
      <img class="imgin" src="https://hires-1317126120.cos.ap-guangzhou.myqcloud.com/9002.jpg" />
      <div class="zhuanji_title"><span class="free-badge">免费</span>莫扎特安魂曲</div>
      <div class="zhuanji_zz">Vienna Philharmonic</div>
      <div class="felx_b"><div class="buhuanhang"><span class="bm">FLAC 24bit/96kHz</span></div></div>
    </a>
  </div>
  <div class="nextbutton more">
    <a href="/search/?key=%E5%8D%A1%E6%8B%89%E6%89%AC&amp;nextid=alb_9002&amp;turn=1&amp;sig=0123456789abcdef0123456789abcdef">加载更多</a>
  </div>
</body></html>"#;

const HIRES_HTML: &str = r#"<!doctype html>
<html><body>
  <div class="classnav">
    <div class="sxcon">
      <span class="sxtitle">流派：</span>
      <div class="search-by">
        <a href="/hires/">全部</a>
        <a href="/hires/?keyworks=%E5%8F%A4%E5%85%B8%E4%B9%90" class="active">古典乐</a>
        <a href="/hires/?keyworks=%E7%88%B5%E5%A3%AB%E4%B9%90">爵士乐</a>
        <a href="/hires/?keyworks=%E6%B5%81%E8%A1%8C%E4%B9%90">流行乐</a>
        <a href="/hires/?keyworks=%E5%85%B6%E5%AE%83%E6%B5%81%E6%B4%BE">其它流派</a>
      </div>
    </div>
    <div class="sxcon">
      <span class="sxtitle">格式：</span>
      <div class="search-by">
        <a href="/hires/?keyworks=FLAC">FLAC</a>
        <a href="/hires/?keyworks=WAV">WAV</a>
        <a href="/hires/?keyworks=DSD64">DSD64</a>
        <a href="/hires/?keyworks=DSD512%7CDSD1024">DSD512|DSD1024</a>
      </div>
    </div>
  </div>
  <div class="tuijian_row">
    <a class="tuijian_item img-badge-box" href="/show/?id=hr_101">
      <img class="imgin" src="/img/hr101.jpg" />
      <img class="am_biaoshi" src="/img/hires.png" />
      <div class="zhuanji_title">四季小提琴协奏曲</div>
      <div class="zhuanji_zz">Anne-Sophie Mutter</div>
      <div class="felx_b"><div class="buhuanhang"><span class="bm">FLAC 24bit/192kHz</span></div></div>
    </a>
  </div>
</body></html>"#;

const CLASS_HTML: &str = r#"<!doctype html>
<html><body>
  <div class="classnav">
    <div class="sxcon">
      <span class="sxtitle">地区：</span>
      <div class="search-by">
        <a href="/class/?keyworks=%E5%86%85%E5%9C%B0">内地</a>
        <a href="/class/?keyworks=%E6%AC%A7%E7%BE%8E">欧美</a>
      </div>
    </div>
    <div class="sxcon">
      <span class="sxtitle">母带格式：</span>
      <div class="search-by">
        <a href="/class/?keyvorks=WAV">WAV</a>
        <a href="/class/?keyvorks=DSD64" class="on">DSD64</a>
      </div>
    </div>
  </div>
  <div class="tuijian_row">
    <a class="tuijian_item img-badge-box" href="/show/?id=cls_55">
      <img class="imgin" src="/img/cls55.jpg" />
      <div class="zhuanji_title">Kind of Blue (SACD ISO)</div>
      <div class="zhuanji_zz">Miles Davis</div>
      <div class="felx_b"><div class="buhuanhang"><span class="bm">DSD64</span></div></div>
    </a>
  </div>
  <div class="nextbutton more">
    <a href="/class/?keyvorks=DSD64&amp;nextid=cls_55&amp;turn=2&amp;sig=fedcba9876543210fedcba9876543210">下一页</a>
  </div>
</body></html>"#;

const CHANPAI_HTML: &str = r#"<!doctype html>
<html><body>
  <div class="itemlist">
    <div class="itemcol">
      <img src="/uploads/labels/dg.png" alt="Deutsche Grammophon" />
      <h3 class="itemtitle">Deutsche Grammophon</h3>
      <p class="itemdesc">德国留声机古典发烧大黄标</p>
      <a class="itembtn" href="/chanpai/?id=dg_01">查看专辑</a>
    </div>
    <div class="itemcol">
      <img src="/uploads/labels/stockfisch.png" alt="Stockfisch Records" />
      <h3 class="itemtitle">Stockfisch Records</h3>
      <p class="itemdesc">德国老虎鱼发烧人声名厂</p>
      <a class="itembtn" href="/chanpai/?id=sf_02">查看专辑</a>
    </div>
  </div>
</body></html>"#;

const FREE_AUDITION_HTML: &str = r#"<!doctype html>
<html><body>
  <div class="audition-group">
    <h2 class="section-title">DSD 免费体验</h2>
    <div class="tuijian_row">
      <a class="tuijian_item img-badge-box" href="/show/?id=free_dsd_1">
        <img class="imgin" src="/img/free1.jpg" />
        <img class="am_biaoshi" src="/img/hires.png" />
        <div class="zhuanji_title">试音天碟 DSD 精选</div>
        <div class="zhuanji_zz">群星</div>
        <div class="felx_b"><div class="buhuanhang"><span class="bm"></span></div></div>
      </a>
    </div>
  </div>
  <div class="audition-group">
    <h2 class="section-title">杜比全景声</h2>
    <div class="tuijian_row">
      <a class="tuijian_item img-badge-box" href="/show/?id=free_atmos_2">
        <img class="imgin" src="/img/free2.jpg" />
        <div class="zhuanji_title">空间音频体验辑</div>
        <div class="zhuanji_zz">Dolby Studio</div>
      </a>
    </div>
  </div>
</body></html>"#;

const LATEST_HTML: &str = r#"<!doctype html>
<html><body>
  <div class="day-item">
    <div class="day-header">
      <span class="day-date">2026-05-12</span>
      <span class="day-update">更新 2 张专辑</span>
    </div>
    <div class="row-item">
      <div class="img-box"><a href="/show/?id=lat_201"><img src="/img/lat201.jpg" /></a></div>
      <div class="text-wrap">
        <div class="title"><a href="/show/?id=lat_201"><span class="vipzs">专享</span>夜曲全集</a></div>
        <div class="desc">肖邦 · DSD128 · 3.8GB</div>
      </div>
    </div>
    <div class="row-item">
      <div class="img-box"><a href="/show/?id=lat_202"><img src="/img/lat202.jpg" /></a></div>
      <div class="text-wrap">
        <div class="title"><a href="/show/?id=lat_202">爵士午夜现场</a></div>
        <div class="desc">Bill Evans · FLAC 24bit/192kHz</div>
      </div>
    </div>
  </div>
</body></html>"#;

const ALBUM_DETAIL_HTML: &str = r#"<!doctype html>
<html><body>
  <img class="detailsimg" src="/uploads/covers/detail_9001.jpg" />
  <div class="details_xx1">
    <div class="details_name"><span class="vipzs">专享</span>贝多芬第九交响曲 (1963 DG 母带版)</div>
    <div class="from"><a href="/search/?key=Karajan"><span class="lanse">Herbert von Karajan</span></a></div>
    <div class="felx_c b60">
      <div class="biaoshi"><a href="/class/?keyvorks=DSD64"><span class="lanse">DSD64 · 1bit/2.8MHz</span></a></div>
    </div>
    <div class="price">VIP 免费下载</div>
  </div>
  <div class="details_xx2">
    <div class="xx2_item">
      <span class="fb color666">专辑流派：</span>
      <span class="color666">古典乐</span>
    </div>
    <div class="xx2_item">
      <span class="fb color666">文件体积：</span>
      <span class="color666">4.28 GB</span>
    </div>
    <div class="xx2_item">
      <span class="fb color666">发行年份：</span>
      <span class="color666">1963</span>
    </div>
  </div>
  <script id="album-audio" type="application/json">
    [
      {
        "name": "I. Allegro ma non troppo",
        "artist": "Berliner Philharmoniker",
        "url": "/audition/9001_01.mp3",
        "cover": "/uploads/covers/detail_9001.jpg"
      },
      {
        "title": "IV. Presto - Ode to Joy",
        "url": "https://cdn.example.com/9001_04.mp3"
      }
    ]
  </script>
  <div class="download_title">百度网盘高速资源（解压密码：hr2026pass）</div>
  <input id="unzip-password" type="text" value="ExactInputPwd#99" />
  <div class="download_btn">
    <a class="go_load" href="https://pan.baidu.com/s/1AbCdEfGhIjKlMnOpQr?pwd=8k2m">百度网盘主链路 (DSD64)</a>
    <a class="go_load" href="https://pan.baidu.com/s/1ZyXwVuTsRqPoNmLkJi?pwd=9z4q">百度网盘备用链路 (FLAC 分轨)</a>
  </div>
  <div id="neirong">
    <table>
      <tbody>
        <tr><td>01. Allegro ma non troppo, un poco maestoso</td><td>15:18</td></tr>
        <tr><td>02. Molto vivace</td><td>10:25</td></tr>
      </tbody>
    </table>
  </div>
</body></html>"#;

const ALBUM_DETAIL_FALLBACK_HTML: &str = r##"<!doctype html>
<html><body>
  <img class="detailsimg" src="/uploads/covers/fb.jpg" />
  <div class="details_xx1">
    <div class="details_name">Fallback Download Album</div>
    <div class="from"><a href="#"><span class="lanse">Solo Artist</span></a></div>
    <div class="felx_c b60"><div class="biaoshi"><a href="#"><span class="lanse">WAV 24bit/96kHz</span></a></div></div>
    <div class="price">免费</div>
  </div>
  <div class="download_title">资源说明（解压密码：cnhifi888）</div>
  <div class="from member-actions">
    <a class="gobuy download-now" href="https://pan.baidu.com/s/1FallbackShare99?PWD=a1b2">立即下载</a>
  </div>
</body></html>"##;

#[test]
fn test_login_form_csrf_and_member_status_parsing() {
    let rules = SiteRules::default_rules();
    let form = parse_login_form(LOGIN_HTML, &rules).expect("login form must parse");
    assert_eq!(form.action_url, "https://hr.cnhifi.net/user/?action=login");
    assert_eq!(form.csrf, "tok_abc123xyz");
    assert_eq!(form.hidden_action.as_deref(), Some("login"));

    let logged_in = parse_member_status(r#"{"phone":"13812345678"}"#).unwrap();
    assert!(logged_in.logged_in);
    assert_eq!(logged_in.phone_masked.as_deref(), Some("138****5678"));

    let logged_out = parse_member_status(r#"{"phone":null}"#).unwrap();
    assert!(!logged_out.logged_in);
    assert_eq!(logged_out.phone_masked, None);
    assert_eq!(mask_phone("13900009999"), "139****9999");
}

#[test]
fn test_search_parsing_vip_free_artist_summary_and_signed_cursor() {
    let rules = SiteRules::default_rules();
    let page = parse_catalog_page(
        CatalogSection::Search,
        SEARCH_HTML,
        "https://hr.cnhifi.net/search/?key=%E5%8D%A1%E6%8B%89%E6%89%AC",
        &rules,
        false,
    )
    .expect("search page should parse");

    let summary = page.artist_summary.expect("artist summary should exist");
    assert_eq!(summary.name, "Herbert von Karajan");
    assert_eq!(summary.album_count, Some(48));
    assert_eq!(summary.bio.as_deref(), Some("柏林爱乐乐团传奇指挥大师。"));
    assert_eq!(
        summary.avatar_url.as_deref(),
        Some("https://hr.cnhifi.net/uploads/artists/karajan.jpg")
    );

    assert_eq!(page.items.len(), 2);
    let first = &page.items[0];
    assert_eq!(first.id, "alb_9001");
    assert_eq!(first.title, "贝多芬第九交响曲 (1963)");
    assert!(first.is_vip_exclusive);
    assert!(!first.is_free);
    assert!(first.is_hires);
    assert_eq!(first.format_badge, "DSD64");
    assert_eq!(first.cover_url, "https://hr.cnhifi.net/uploads/covers/9001.jpg");

    let second = &page.items[1];
    assert_eq!(second.id, "alb_9002");
    assert_eq!(second.title, "莫扎特安魂曲");
    assert!(!second.is_vip_exclusive);
    assert!(second.is_free);
    assert!(!second.is_hires);

    // Server-signed cursor preserved verbatim!
    assert_eq!(
        page.next_cursor_url.as_deref(),
        Some("https://hr.cnhifi.net/search/?key=%E5%8D%A1%E6%8B%89%E6%89%AC&nextid=alb_9002&turn=1&sig=0123456789abcdef0123456789abcdef")
    );
}

#[test]
fn test_hires_keyworks_and_class_keyvorks_filters() {
    let rules = SiteRules::default_rules();

    let hires = parse_catalog_page(
        CatalogSection::Hires,
        HIRES_HTML,
        "https://hr.cnhifi.net/hires/?keyworks=%E5%8F%A4%E5%85%B8%E4%B9%90",
        &rules,
        false,
    )
    .expect("hires should parse");
    assert_eq!(hires.filter_groups.len(), 2);
    assert_eq!(hires.filter_groups[0].title, "流派");
    assert_eq!(hires.filter_groups[0].options[1].param_name, "keyworks");
    assert_eq!(hires.filter_groups[0].options[1].param_value, "古典乐");
    assert!(hires.filter_groups[0].options[1].active);
    assert_eq!(hires.filter_groups[1].options[3].param_value, "DSD512|DSD1024");

    let class_page = parse_catalog_page(
        CatalogSection::Class,
        CLASS_HTML,
        "https://hr.cnhifi.net/class/?keyvorks=DSD64",
        &rules,
        false,
    )
    .expect("class should parse");
    assert_eq!(class_page.filter_groups.len(), 2);
    // Region group keeps `keyworks`
    assert_eq!(class_page.filter_groups[0].options[0].param_name, "keyworks");
    assert_eq!(class_page.filter_groups[0].options[0].param_value, "内地");
    // Format group keeps literal site typo `keyvorks`!
    assert_eq!(class_page.filter_groups[1].options[0].param_name, "keyvorks");
    assert_eq!(class_page.filter_groups[1].options[0].param_value, "WAV");
    assert_eq!(class_page.filter_groups[1].options[1].param_name, "keyvorks");
    assert_eq!(class_page.filter_groups[1].options[1].param_value, "DSD64");
    assert!(class_page.filter_groups[1].options[1].active);

    assert_eq!(
        class_page.next_cursor_url.as_deref(),
        Some("https://hr.cnhifi.net/class/?keyvorks=DSD64&nextid=cls_55&turn=2&sig=fedcba9876543210fedcba9876543210")
    );
}

#[test]
fn test_chanpai_free_audition_and_latest_with_new_release_notice() {
    let rules = SiteRules::default_rules();

    let chanpai = parse_catalog_page(
        CatalogSection::Chanpai,
        CHANPAI_HTML,
        "https://hr.cnhifi.net/chanpai/",
        &rules,
        false,
    )
    .unwrap();
    assert_eq!(chanpai.labels.len(), 2);
    assert_eq!(chanpai.labels[0].id, "dg_01");
    assert_eq!(chanpai.labels[0].name, "Deutsche Grammophon");
    assert_eq!(chanpai.labels[0].url, "https://hr.cnhifi.net/chanpai/?id=dg_01");

    let free = parse_catalog_page(
        CatalogSection::FreeAudition,
        FREE_AUDITION_HTML,
        "https://hr.cnhifi.net/free-audition/",
        &rules,
        false,
    )
    .unwrap();
    assert_eq!(free.items.len(), 2);
    assert!(free.items.iter().all(|c| c.is_free));
    assert_eq!(free.items[0].format_badge, "DSD");
    assert_eq!(free.items[1].format_badge, "杜比全景声");

    let latest = parse_catalog_page(
        CatalogSection::Latest,
        LATEST_HTML,
        "https://hr.cnhifi.net/latest/",
        &rules,
        false,
    )
    .unwrap();
    assert_eq!(latest.latest_groups.len(), 1);
    assert_eq!(latest.latest_groups[0].date, "2026-05-12");
    assert_eq!(latest.latest_groups[0].summary, "更新 2 张专辑");
    assert_eq!(latest.latest_groups[0].items.len(), 2);
    assert_eq!(latest.latest_groups[0].items[0].title, "夜曲全集");
    assert!(latest.latest_groups[0].items[0].is_vip_exclusive);
    assert_eq!(latest.latest_groups[0].items[0].format_badge, "DSD128");

    let mut seen = HashSet::new();
    seen.insert("lat_202".to_string());
    let notice = build_new_release_notice(&latest.latest_groups, &seen)
        .expect("should detect 1 unseen album");
    assert_eq!(notice.latest_date, "2026-05-12");
    assert_eq!(notice.new_count, 1);
    assert_eq!(notice.latest_titles, vec!["夜曲全集".to_string()]);
}

#[test]
fn test_album_detail_extraction_primary_and_fallback_and_audition_shapes() {
    let rules = SiteRules::default_rules();
    let detail = parse_album_detail(
        "alb_9001",
        ALBUM_DETAIL_HTML,
        "https://hr.cnhifi.net/show/?id=alb_9001",
        &rules,
    )
    .expect("album detail should parse");

    assert_eq!(detail.id, "alb_9001");
    assert_eq!(detail.title, "贝多芬第九交响曲 (1963 DG 母带版)");
    assert_eq!(detail.artist, "Herbert von Karajan");
    assert_eq!(detail.format_spec, "DSD64 · 1bit/2.8MHz");
    assert_eq!(detail.price_text.as_deref(), Some("VIP 免费下载"));
    assert_eq!(detail.cover_url, "https://hr.cnhifi.net/uploads/covers/detail_9001.jpg");

    // Specs must NOT duplicate the `span.fb.color666` label into the value!
    assert_eq!(
        detail.specs,
        vec![
            ("专辑流派".to_string(), "古典乐".to_string()),
            ("文件体积".to_string(), "4.28 GB".to_string()),
            ("发行年份".to_string(), "1963".to_string()),
        ]
    );

    assert_eq!(detail.audition_tracks.len(), 2);
    assert_eq!(detail.audition_tracks[0].title, "I. Allegro ma non troppo");
    assert_eq!(detail.audition_tracks[0].url, "https://hr.cnhifi.net/audition/9001_01.mp3");
    assert_eq!(detail.audition_tracks[1].artist, "Herbert von Karajan");

    // Multi-link Baidu extraction + share_id + pwd
    assert_eq!(detail.download_links.len(), 2);
    assert_eq!(detail.download_links[0].share_id.as_deref(), Some("1AbCdEfGhIjKlMnOpQr"));
    assert_eq!(detail.download_links[0].pwd.as_deref(), Some("8k2m"));
    assert_eq!(detail.download_links[1].share_id.as_deref(), Some("1ZyXwVuTsRqPoNmLkJi"));
    assert_eq!(detail.download_links[1].pwd.as_deref(), Some("9z4q"));

    // Primary `#unzip-password` input takes precedence
    assert_eq!(detail.unzip_password.as_deref(), Some("ExactInputPwd#99"));
    assert!(detail.description_text.contains("01. Allegro ma non troppo"));

    // Fallback selector (`div.from.member-actions > a.gobuy.download-now`) + regex unzip password fallback
    let fb = parse_album_detail(
        "fb_1",
        ALBUM_DETAIL_FALLBACK_HTML,
        "https://hr.cnhifi.net/show/?id=fb_1",
        &rules,
    )
    .unwrap();
    assert_eq!(fb.download_links.len(), 1);
    assert_eq!(fb.download_links[0].share_id.as_deref(), Some("1FallbackShare99"));
    assert_eq!(fb.download_links[0].pwd.as_deref(), Some("a1b2"));
    assert_eq!(fb.unzip_password.as_deref(), Some("cnhifi888"));

    // Single-object & wrapped-object APlayer JSON shapes
    let single = parse_audition_tracks(
        r#"{"title":"Track A","url":"/a.mp3"}"#,
        "FallbackArtist",
        "https://hr.cnhifi.net/c.jpg",
        &rules,
    );
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].artist, "FallbackArtist");
    assert_eq!(single[0].url, "https://hr.cnhifi.net/a.mp3");
    assert_eq!(
        single[0].cover_url.as_deref(),
        Some("https://hr.cnhifi.net/c.jpg")
    );

    let wrapped = parse_audition_tracks(
        r#"{"audio":[{"name":"Track B","author":"Singer B","src":"/b.mp3"}]}"#,
        "FallbackArtist",
        "",
        &rules,
    );
    assert_eq!(wrapped.len(), 1);
    assert_eq!(wrapped[0].title, "Track B");
    assert_eq!(wrapped[0].artist, "Singer B");
    assert_eq!(wrapped[0].cover_url, None);
}

#[test]
fn test_auth_redirect_detection_and_cookie_jar() {
    let rules = SiteRules::default_rules();
    assert!(detect_auth_redirect(
        "https://hr.cnhifi.net/user/?action=login",
        "<html></html>",
        &rules
    ));
    assert!(detect_auth_redirect(
        "https://hr.cnhifi.net/hires/",
        LOGIN_HTML,
        &rules
    ));
    assert!(!detect_auth_redirect(
        "https://hr.cnhifi.net/hires/",
        HIRES_HTML,
        &rules
    ));

    let jar = SiteCookieJar::new();
    let count = jar
        .import_cookie_header("Cookie: PHPSESSID=sess123; uid=42", "https://hr.cnhifi.net")
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(jar.snapshot().len(), 2);
}

#[test]
fn test_build_catalog_urls_preserve_keyworks_and_keyvorks() {
    let db = Database::new_in_memory().expect("in-memory db");
    let service = SiteService::with_rules(db, SiteRules::default_rules(), None).unwrap();

    assert_eq!(
        service
            .build_catalog_url(&CatalogQuery {
                section: CatalogSection::Hires,
                keyword: None,
                param_name: None,
                param_value: Some("FLAC".to_string()),
                label_id: None,
                force_refresh: false,
            })
            .unwrap(),
        "https://hr.cnhifi.net/hires/?keyworks=FLAC"
    );

    assert_eq!(
        service
            .build_catalog_url(&CatalogQuery {
                section: CatalogSection::Class,
                keyword: None,
                param_name: Some("keyvorks".to_string()),
                param_value: Some("WAV".to_string()),
                label_id: None,
                force_refresh: false,
            })
            .unwrap(),
        "https://hr.cnhifi.net/class/?keyvorks=WAV"
    );

    assert_eq!(
        service
            .build_catalog_url(&CatalogQuery {
                section: CatalogSection::Class,
                keyword: None,
                param_name: None,
                param_value: Some("DSD64".to_string()),
                label_id: None,
                force_refresh: false,
            })
            .unwrap(),
        "https://hr.cnhifi.net/class/?keyvorks=DSD64"
    );

    assert_eq!(
        service
            .build_catalog_url(&CatalogQuery {
                section: CatalogSection::Class,
                keyword: None,
                param_name: Some("keyworks".to_string()),
                param_value: Some("欧美".to_string()),
                label_id: None,
                force_refresh: false,
            })
            .unwrap(),
        "https://hr.cnhifi.net/class/?keyworks=%E6%AC%A7%E7%BE%8E"
    );

    assert_eq!(
        service
            .build_catalog_url(&CatalogQuery {
                section: CatalogSection::Chanpai,
                keyword: None,
                param_name: None,
                param_value: None,
                label_id: Some("dg_01".to_string()),
                force_refresh: false,
            })
            .unwrap(),
        "https://hr.cnhifi.net/chanpai/?id=dg_01"
    );
}

#[tokio::test]
async fn test_site_service_hot_reload_rules_auth_redirect_cache_and_rate_limit() {
    let hit_counter = Arc::new(AtomicUsize::new(0));
    let hit_counter_srv = Arc::clone(&hit_counter);
    let latest_version = Arc::new(AtomicUsize::new(0));
    let latest_version_srv = Arc::clone(&latest_version);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let counter = Arc::clone(&hit_counter_srv);
            let latest_ver = Arc::clone(&latest_version_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let has_session = req.contains("PHPSESSID=valid_session");
                counter.fetch_add(1, Ordering::SeqCst);

                let response = match (method, path) {
                    ("GET", "/user/?action=login") => {
                        http_ok("text/html; charset=utf-8", LOGIN_HTML, None)
                    }
                    ("POST", "/user/?action=login") => http_redirect(
                        "/hires/",
                        Some("PHPSESSID=valid_session; Path=/; HttpOnly"),
                    ),
                    ("GET", "/member-status.php") => {
                        let body = if has_session {
                            r#"{"phone":"13812345678"}"#
                        } else {
                            r#"{"phone":null}"#
                        };
                        http_ok("application/json", body, None)
                    }
                    ("GET", p) if p.starts_with("/hires/") => {
                        if !has_session {
                            http_redirect("/user/?action=login", None)
                        } else {
                            http_ok("text/html; charset=utf-8", HIRES_HTML, None)
                        }
                    }
                    ("GET", p) if p.starts_with("/latest/") => {
                        if !has_session {
                            http_redirect("/user/?action=login", None)
                        } else if latest_ver.load(Ordering::SeqCst) == 0 {
                            http_ok("text/html; charset=utf-8", LATEST_HTML, None)
                        } else {
                            let updated = LATEST_HTML.replacen(
                                "</div>\n    <div class=\"row-item\">",
                                "</div>\n    <div class=\"row-item\"><div class=\"img-box\"><a href=\"/show/?id=lat_999\"><img src=\"/img/lat999.jpg\" /></a></div><div class=\"text-wrap\"><div class=\"title\"><a href=\"/show/?id=lat_999\">全新上架交响曲</a></div><div class=\"desc\">DSD256</div></div></div>\n    <div class=\"row-item\">",
                                1,
                            );
                            http_ok("text/html; charset=utf-8", &updated, None)
                        }
                    }
                    ("GET", p) if p.starts_with("/show/") => {
                        if !has_session {
                            http_redirect("/user/?action=login", None)
                        } else {
                            http_ok("text/html; charset=utf-8", ALBUM_DETAIL_HTML, None)
                        }
                    }
                    _ => http_ok(
                        "text/html; charset=utf-8",
                        "<html><body>not found</body></html>",
                        None,
                    ),
                };

                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });

    let db = Database::new_in_memory().expect("in-memory sqlite db");
    let mut rules = SiteRules::default_rules();
    rules.base_url = base_url.clone();
    rules.politeness.min_request_interval_ms = 120; // Fast enough for unit tests while verifying spacing.
    let service = SiteService::with_rules(db.clone(), rules.clone(), None).unwrap();

    // 1. Unauthenticated catalog fetch must return SiteAuthRequired on 302 -> /user/?action=login.
    let unauth = service
        .fetch_catalog(CatalogQuery {
            section: CatalogSection::Hires,
            keyword: None,
            param_name: None,
            param_value: None,
            label_id: None,
            force_refresh: false,
        })
        .await;
    assert!(matches!(unauth, Err(AppError::SiteAuthRequired)));

    // 2. Login with CSRF + hidden action succeeds and persists DPAPI-encrypted session cookies.
    let status = service.login("13812345678", "secret_pw", true).await.unwrap();
    assert!(status.logged_in);
    assert_eq!(status.phone_masked.as_deref(), Some("138****5678"));
    assert!(db.has_secret("site_session_cookies").unwrap());

    // Confirm another SiteService instance hydrates the persisted encrypted cookies cleanly!
    let service_restarted = SiteService::with_rules(db.clone(), rules, None).unwrap();
    let restarted_status = service_restarted.auth_status().await.unwrap();
    assert!(restarted_status.logged_in);

    // 3. Authenticated catalog fetch works, cache hit skips live HTTP, force_refresh respects spacing.
    let hits_before = hit_counter.load(Ordering::SeqCst);
    let page1 = service
        .fetch_catalog(CatalogQuery {
            section: CatalogSection::Hires,
            keyword: None,
            param_name: Some("keyworks".to_string()),
            param_value: Some("古典乐".to_string()),
            label_id: None,
            force_refresh: false,
        })
        .await
        .unwrap();
    assert!(!page1.from_cache);
    assert_eq!(page1.items.len(), 1);
    assert_eq!(hit_counter.load(Ordering::SeqCst), hits_before + 1);

    let page2 = service
        .fetch_catalog(CatalogQuery {
            section: CatalogSection::Hires,
            keyword: None,
            param_name: Some("keyworks".to_string()),
            param_value: Some("古典乐".to_string()),
            label_id: None,
            force_refresh: false,
        })
        .await
        .unwrap();
    assert!(page2.from_cache);
    assert_eq!(hit_counter.load(Ordering::SeqCst), hits_before + 1);

    let t0 = Instant::now();
    let page3 = service
        .fetch_catalog(CatalogQuery {
            section: CatalogSection::Hires,
            keyword: None,
            param_name: Some("keyworks".to_string()),
            param_value: Some("古典乐".to_string()),
            label_id: None,
            force_refresh: true,
        })
        .await
        .unwrap();
    assert!(!page3.from_cache);
    assert_eq!(hit_counter.load(Ordering::SeqCst), hits_before + 2);
    assert!(t0.elapsed().as_millis() >= 100);

    // 4. Album detail live fetch via mock server.
    let detail = service
        .fetch_album_detail("alb_9001", None, false)
        .await
        .unwrap();
    assert_eq!(detail.download_links.len(), 2);
    assert_eq!(detail.unzip_password.as_deref(), Some("ExactInputPwd#99"));

    // 5. `/latest/` new-release poller: first check sets baseline (None), second check detects newly added release.
    assert!(service.check_new_releases().await.unwrap().is_none());
    latest_version.store(1, Ordering::SeqCst);
    let notice = service
        .check_new_releases()
        .await
        .unwrap()
        .expect("must detect new release after /latest/ updates");
    assert_eq!(notice.new_count, 1);
    assert_eq!(notice.latest_titles, vec!["全新上架交响曲".to_string()]);

    // 6. Hot-reload rules JSON (reject invalid JSON / invalid CSS selector, apply selector live).
    assert!(service.import_rules_json("{ invalid json").is_err());

    let mut invalid_css = service.current_rules();
    invalid_css.detail.title_selector = "div[[[broken".to_string();
    assert!(service
        .import_rules_json(&invalid_css.to_pretty_json().unwrap())
        .is_err());

    let mut modified = service.current_rules();
    modified.version = "1.1.0-hot".to_string();
    modified.detail.title_selector = "div.details_xx1 .price".to_string();
    let modified_json = modified.to_pretty_json().unwrap();
    let reloaded = service.import_rules_json(&modified_json).unwrap();
    assert_eq!(reloaded.version, "1.1.0-hot");
    assert!(service.export_rules_json().unwrap().contains("1.1.0-hot"));

    // Cache was evicted on hot-reload, so detail fetch immediately uses the new title selector.
    let hot_detail = service
        .fetch_album_detail("alb_9001", None, false)
        .await
        .unwrap();
    assert_eq!(hot_detail.title, "VIP 免费下载");

    // 7. Same-origin guard rejects external cursor URLs.
    let evil = service
        .fetch_catalog_by_url(CatalogSection::Hires, "https://evil.example.com/pwn", false)
        .await;
    assert!(evil.is_err());

    // 8. Reset rules restores bundled defaults and logout clears persisted cookies.
    let reset_json = service.reset_rules_json().unwrap();
    assert!(reset_json.contains("\"version\": \"1.1.0\""));
    assert_eq!(service.current_rules().base_url, "https://hr.cnhifi.net");

    service.logout().await.unwrap();
    assert!(!db.has_secret("site_session_cookies").unwrap());
}

fn http_ok(content_type: &str, body: &str, set_cookie: Option<&str>) -> String {
    let cookie_hdr = set_cookie
        .map(|c| format!("Set-Cookie: {c}\r\n"))
        .unwrap_or_default();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{cookie_hdr}Connection: close\r\n\r\n{body}",
        body.len()
    )
}

fn http_redirect(location: &str, set_cookie: Option<&str>) -> String {
    let cookie_hdr = set_cookie
        .map(|c| format!("Set-Cookie: {c}\r\n"))
        .unwrap_or_default();
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n{cookie_hdr}Connection: close\r\n\r\n"
    )
}

#[test]
fn test_decode_html_entities_single_double_hex_and_parsed_pages() {
    use crate::site::parser::decode_html_entities;

    // Single-encoded decimal & hex Korean entities
    assert_eq!(
        decode_html_entities("WENDY - &#50924;&#46356; - Cerulean Verge"),
        "WENDY - 웬디 - Cerulean Verge"
    );
    assert_eq!(decode_html_entities("&#xC6EC;&#xB514;"), "웬디");
    assert_eq!(decode_html_entities("&#xc6ec;&#xb514;"), "웬디");

    // Double-encoded entities (the real hr.cnhifi.net bug pattern)
    assert_eq!(decode_html_entities("&amp;#50924;&amp;#46356;"), "웬디");
    assert_eq!(
        decode_html_entities("WENDY - &amp;#50924;&amp;#46356; - Cerulean Verge"),
        "WENDY - 웬디 - Cerulean Verge"
    );
    assert_eq!(decode_html_entities("&amp;#xC6EC;&amp;#xB514;"), "웬디");

    // Named entities & preservation of ordinary ampersands
    assert_eq!(
        decode_html_entities("R&amp;B &lt;Live&gt; &quot;Wendy&#39;s&apos; Night&quot;&nbsp;2025"),
        "R&B <Live> \"Wendy's' Night\" 2025"
    );
    assert_eq!(decode_html_entities("R&B & Jazz; 100%"), "R&B & Jazz; 100%");

    // End-to-end HTML parsing with double-encoded entities in catalog, detail, description, tracklist & labels
    let rules = SiteRules::default_rules();
    let catalog_html = r#"<!doctype html>
    <html><body>
      <div class="tuijian_row">
        <a class="tuijian_item img-badge-box" href="/show/?id=wendy_01">
          <img class="imgin" src="/uploads/wendy.jpg" />
          <div class="zhuanji_title">WENDY - &amp;#50924;&amp;#46356; - Cerulean Verge</div>
          <div class="zhuanji_zz">&amp;#50924;&amp;#46356; (WENDY)</div>
          <div class="felx_b"><div class="buhuanhang"><span class="bm">FLAC 24bit/96kHz</span></div></div>
        </a>
      </div>
    </body></html>"#;

    let page = parse_catalog_page(
        CatalogSection::Hires,
        catalog_html,
        "https://hr.cnhifi.net/hires/",
        &rules,
        false,
    )
    .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].title, "WENDY - 웬디 - Cerulean Verge");
    assert_eq!(page.items[0].artist, "웬디 (WENDY)");

    let detail_html = r##"<!doctype html>
    <html><body>
      <img class="detailsimg" src="/uploads/wendy.jpg" />
      <div class="details_xx1">
        <div class="details_name">WENDY - &amp;#50924;&amp;#46356; - Cerulean Verge</div>
        <div class="from"><a href="#"><span class="lanse">&amp;#50924;&amp;#46356;</span></a></div>
        <div class="felx_c b60"><div class="biaoshi"><a href="#"><span class="lanse">FLAC 24bit/96kHz</span></a></div></div>
      </div>
      <div id="neirong">
        <p>01. &amp;#50924;&amp;#46356; - Fireproof</p>
        <p>02. Sunkiss &amp;amp; Starlight</p>
      </div>
    </body></html>"##;

    let detail = parse_album_detail(
        "wendy_01",
        detail_html,
        "https://hr.cnhifi.net/show/?id=wendy_01",
        &rules,
    )
    .unwrap();
    assert_eq!(detail.title, "WENDY - 웬디 - Cerulean Verge");
    assert_eq!(detail.artist, "웬디");
    assert!(detail.description_text.contains("01. 웬디 - Fireproof"));
    assert_eq!(detail.tracklist[0], "웬디 - Fireproof");
    assert_eq!(detail.tracklist[1], "Sunkiss & Starlight");
}

#[test]
fn test_hires_live_p_more_pagination_selecttab_and_dl_filter_groups() {
    let rules = SiteRules::default_rules();
    let live_hires_html = r#"<!doctype html>
    <html><body>
      <div class="classnav">
        <div class="sxcon">
          <div class="search-by">
            <dl class="relative clearfix">
              <dd class="floatLeft">
                <a href="/hires/?keyworks=%E5%8F%A4%E5%85%B8%E4%B9%90">古典乐 (49682)</a>
                <a href="/hires/?keyworks=%E7%88%B5%E5%A3%AB%E4%B9%90" class="selecttab">爵士乐 (10776)</a>
                <a href="/hires/?keyworks=%E6%B5%81%E8%A1%8C%E4%B9%90">流行乐 (65623)</a>
                <a href="/hires/?keyworks=%E5%85%B6%E5%AE%83%E6%B5%81%E6%B4%BE">其它流派 (1536)</a>
              </dd>
            </dl>
            <dl class="relative clearfix">
              <dd class="floatLeft">
                <a href="/hires/?keyworks=%E5%86%85%E5%9C%B0">内地 (24555)</a>
                <a href="/hires/?keyworks=%E6%B8%AF%E5%8F%B0">港台 (24659)</a>
                <a href="/hires/?keyworks=%E6%AC%A7%E7%BE%8E">欧美 (29397)</a>
                <a href="/hires/?keyworks=%E6%97%A5%E9%9F%A9">日韩 (25313)</a>
              </dd>
            </dl>
            <dl class="relative clearfix">
              <dd class="floatLeft">
                <a href="/hires/?keyworks=FLAC">FLAC (62242)</a>
                <a href="/hires/?keyworks=WAV">WAV (22917)</a>
                <a href="/hires/?keyworks=DSD64">DSD64 (21682)</a>
              </dd>
            </dl>
          </div>
        </div>
      </div>
      <div class="tuijian_row">
        <a class="tuijian_item img-badge-box" href="/show/?id=114212">
          <img class="imgin" src="/uploads/jazz_114212.jpg" />
          <div class="zhuanji_title">More Than You Know</div>
          <div class="zhuanji_zz">Alice Carreri</div>
          <div class="felx_b"><div class="buhuanhang"><span class="bm">FLAC|44.1kHz/24bit</span></div></div>
        </a>
      </div>
      <p class="more">
        <a href="/hires/?keyworks=%E7%88%B5%E5%A3%AB%E4%B9%90&amp;nextid=114212&amp;turn=1&amp;nextdate=2026-11-14+00%3A00%3A00.0000000&amp;sig=c8302db4d27832e576a177c034856515">加载下一页</a>
      </p>
    </body></html>"#;

    let page = parse_catalog_page(
        CatalogSection::Hires,
        live_hires_html,
        "https://hr.cnhifi.net/hires/",
        &rules,
        false,
    )
    .expect("live hires layout should parse");

    assert_eq!(page.filter_groups.len(), 3);
    assert_eq!(page.filter_groups[0].title, "流派");
    assert_eq!(page.filter_groups[1].title, "地区");
    assert_eq!(page.filter_groups[2].title, "规格");

    let jazz = &page.filter_groups[0].options[1];
    assert_eq!(jazz.param_name, "keyworks");
    assert_eq!(jazz.param_value, "爵士乐");
    assert!(jazz.active, "class=selecttab must mark option active");

    assert_eq!(
        page.next_cursor_url.as_deref(),
        Some("https://hr.cnhifi.net/hires/?keyworks=%E7%88%B5%E5%A3%AB%E4%B9%90&nextid=114212&turn=1&nextdate=2026-11-14+00%3A00%3A00.0000000&sig=c8302db4d27832e576a177c034856515")
    );

    // Verify fallback parser also recovers p.more even if given a legacy 1.0.0 rules struct.
    let mut legacy_rules = SiteRules::default_rules();
    legacy_rules.catalog.next_cursor_selector =
        "div.nextbutton.more > a, div.nextbutton > a".to_string();
    let legacy_page = parse_catalog_page(
        CatalogSection::Hires,
        live_hires_html,
        "https://hr.cnhifi.net/hires/",
        &legacy_rules,
        false,
    )
    .expect("legacy rules should still recover p.more via fallback");
    assert_eq!(legacy_page.next_cursor_url, page.next_cursor_url);
}
