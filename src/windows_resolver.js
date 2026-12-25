// Yalnızca oturumun izin verdiği açık FULL akışları yerel çözücüye ver.
// Korumalı medya WebView oynatıcısında kalır.
async function resolveNative({id, token}, prefetch = false) {
    let source = null;
    let verified = false;
    try {
        // Sıradaki parça hazırlanırken çalana dokunulmaz.
        if (!prefetch) window.__nocturneCommand('stop');
        const user = await gwPost('deezer.getUserData', {});
        const license = user?.USER?.OPTIONS?.license_token || user?.PLAYER_TOKEN;
        const listed = (await gwPost('song.getListData', {sng_ids:[id]}))?.data?.[0];
        const song = listed?.FALLBACK?.TRACK_TOKEN ? listed.FALLBACK : listed;
        if (!license || !song?.TRACK_TOKEN) return;
        const names = getDesiredFormatsForQuality(window.__nocturneTargetQuality).map(f => f.format);
        const response = await nativeFetch('https://media.deezer.com/v1/get_url', {
            method:'POST', headers:{'Content-Type':'application/json'},
            body:JSON.stringify({license_token:license,track_tokens:[song.TRACK_TOKEN],
                media:[{type:'FULL',formats:names.map(format => ({cipher:'NONE',format}))}]})
        });
        if (!response.ok) return;
        const reply = await response.json();
        verified = Number(user?.USER?.USER_ID || 0) > 0;
        const media = reply?.data?.[0]?.media?.find(m =>
            m.type === 'FULL' && m.cipher?.type === 'NONE' && names.includes(m.format));
        const url = media?.sources?.[0]?.url;
        const cover = song.ALB_PICTURE || listed.ALB_PICTURE;
        if (url) source = {url, format:media.format,
            title:song.SNG_TITLE || listed.SNG_TITLE || '',
            artist:song.ART_NAME || listed.ART_NAME || '',
            duration:Number(song.DURATION || listed.DURATION || 0),
            artwork:cover ? 'https://e-cdns-images.dzcdn.net/images/cover/'+cover+'/500x500-000000-80-0-0.jpg' : ''};
    } catch (_) {
        // Hata yanıtı oturum veya URL içerebilir.
    } finally {
        window.chrome.webview.postMessage('NOCTURNE_NATIVE:'+JSON.stringify({token,prefetch,verified,source}));
    }
}
