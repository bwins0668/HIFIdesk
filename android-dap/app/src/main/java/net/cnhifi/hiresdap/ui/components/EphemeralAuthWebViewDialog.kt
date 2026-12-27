package net.cnhifi.hiresdap.ui.components

import android.annotation.SuppressLint
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.net.Uri
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.zIndex
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import net.cnhifi.hiresdap.state.AuthWebViewMode
import net.cnhifi.hiresdap.state.AuthWebViewRequest
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale

private val DEFAULT_SITE_LOGIN_URL: String =
    listOf("https://", "hr", ".", "cnhifi", ".", "net", "/user/?action=login").joinToString("")

private const val BAIDU_MOBILE_PASSPORT_URL: String =
    "https://wappass.baidu.com/passport/?login&tpl=netdisk&u=https%3A%2F%2Fpan.baidu.com%2Fdisk%2Fmain"

private const val BAIDU_DESKTOP_QR_URL: String =
    "https://passport.baidu.com/v2/?login&tpl=mn&u=https%3A%2F%2Fpan.baidu.com%2Fdisk%2Fmain"

private const val MOBILE_CHROME_UA: String =
    "Mozilla/5.0 (Linux; Android 13; Mobile) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Mobile Safari/537.36"

private const val DESKTOP_CHROME_UA: String =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"

private const val SCROLL_BAIDU_SUBMIT_INTO_VIEW_JS: String =
    "(function(){var b=document.querySelector('input[type=submit],button[type=submit],.pass-button-submit,#TANGRAM__PSP_4__submit');if(b){b.scrollIntoView({behavior:'smooth',block:'center'});}})()"

private val BAIDU_COOKIE_ORIGINS: List<String> = listOf(
    "https://pan.baidu.com/",
    "https://pcs.baidu.com/",
    "https://passport.baidu.com/",
    "https://wappass.baidu.com/",
    "https://baidu.com/",
    "https://www.baidu.com/",
)

private val COOKIE_HEADER_PREFIX_RE = Regex("^cookie\\s*:\\s*", RegexOption.IGNORE_CASE)
private val LEADING_COOKIE_KEY_RE = Regex("^[A-Za-z_][A-Za-z0-9_]{0,23}=")

private enum class BaiduLoginTab(val label: String) {
    ACCOUNT_SMS("账号 / 短信"),
    QR_SCAN("手机扫码"),
    PASTE_TOKEN("粘贴凭证"),
}

/**
 * Convenience overload accepting [AuthWebViewRequest].
 */
@Composable
fun EphemeralAuthWebViewDialog(
    request: AuthWebViewRequest,
    onDismiss: () -> Unit,
    onCookiesExtracted: (cookieHeader: String) -> Unit,
) {
    EphemeralAuthWebViewDialog(
        mode = request.mode.wireValue,
        onDismiss = onDismiss,
        onCookiesExtracted = onCookiesExtracted,
        initialUrlOverride = request.initialUrl.ifBlank { null },
        titleOverride = request.title.ifBlank { null },
        hintOverride = request.hint.ifBlank { null },
    )
}

/**
 * Full-screen in-window ephemeral auth overlay (`"site"` or `"baidu"`).
 *
 * Rendered directly inside `MainActivity`'s primary window (rather than a secondary popup
 * `Dialog` window) so Android 13 `InputMethodManager` binds native soft-keyboard focus cleanly
 * to HTML `<input type="text">` / `<input type="password">` fields inside [WebView].
 *
 * On disposal, flushes [CookieManager] first and destroys the underlying [WebView] completely
 * so 0 MB WebView renderer RAM remains after login while preserving persistent auth cookies.
 */
@SuppressLint("SetJavaScriptEnabled", "ClickableViewAccessibility")
@Composable
fun EphemeralAuthWebViewDialog(
    mode: String,
    onDismiss: () -> Unit,
    onCookiesExtracted: (cookieHeader: String) -> Unit,
    initialUrlOverride: String? = null,
    titleOverride: String? = null,
    hintOverride: String? = null,
) {
    val context = LocalContext.current
    val isBaidu = mode.equals(AuthWebViewMode.BAIDU.wireValue, ignoreCase = true)
    val startUrl = remember(isBaidu, initialUrlOverride) {
        if (isBaidu) {
            resolveBaiduMobileStartUrl(initialUrlOverride)
        } else {
            initialUrlOverride?.trim()?.takeIf { it.isNotEmpty() } ?: DEFAULT_SITE_LOGIN_URL
        }
    }

    val dialogTitle = titleOverride ?: if (isBaidu) "百度网盘网页登录" else "网页登录"
    val dialogHint = hintOverride ?: if (isBaidu) {
        "登录成功后将自动识别并保存凭证，也可点击下方按钮同步"
    } else {
        "完成网页登录后点击下方按钮同步登录状态"
    }

    var baiduTab by remember(isBaidu) { mutableStateOf(BaiduLoginTab.ACCOUNT_SMS) }
    val isPasteTab = isBaidu && baiduTab == BaiduLoginTab.PASTE_TOKEN
    val currentTabStartUrl = when {
        !isBaidu -> startUrl
        baiduTab == BaiduLoginTab.QR_SCAN -> BAIDU_DESKTOP_QR_URL
        else -> startUrl
    }

    var webViewRef by remember { mutableStateOf<WebView?>(null) }
    var lastLoadedBaiduTab by remember { mutableStateOf(baiduTab) }
    var clearHistoryOnNextFinish by remember { mutableStateOf(false) }
    var loadProgress by remember { mutableIntStateOf(15) }
    var isLoading by remember { mutableStateOf(true) }
    var activeUrl by remember(currentTabStartUrl) { mutableStateOf(currentTabStartUrl) }
    var statusError by remember { mutableStateOf<String?>(null) }
    var autoSyncNotice by remember { mutableStateOf<String?>(null) }
    var syncing by remember { mutableStateOf(false) }
    var autoSynced by remember { mutableStateOf(false) }
    var pastedCredential by remember { mutableStateOf("") }

    // Snapshot any pre-existing BDUSS / BDUSS_BFESS at open time so remembered-account login
    // prompts on wappass.baidu.com / passport.baidu.com never prematurely fire or accept stale cookies.
    val initialBaiduToken = remember(isBaidu) {
        if (isBaidu) {
            extractBaiduBdussToken(collectMergedCookies(true, startUrl, startUrl))
        } else {
            null
        }
    }

    // Navigate back inside multi-step SMS / QR / verification WebView flows before dismissing overlay
    BackHandler(enabled = true) {
        val webView = webViewRef
        if (!isPasteTab && webView != null && webView.canGoBack()) {
            statusError = null
            webView.goBack()
        } else {
            onDismiss()
        }
    }

    // Reset syncing lock after 2.5s if the overlay is still open (e.g. verification error toast)
    // so the user stays on their live WebView session and can retry immediately.
    LaunchedEffect(syncing) {
        if (syncing) {
            delay(2_500L)
            syncing = false
        }
    }

    // Switch live WebView UA / viewport / URL cleanly when toggling between Baidu Account & QR tabs
    LaunchedEffect(isBaidu, baiduTab) {
        if (!isBaidu || baiduTab == BaiduLoginTab.PASTE_TOKEN) return@LaunchedEffect
        val view = webViewRef ?: return@LaunchedEffect
        if (lastLoadedBaiduTab == baiduTab) return@LaunchedEffect
        lastLoadedBaiduTab = baiduTab
        statusError = null
        val nextUrl = if (baiduTab == BaiduLoginTab.QR_SCAN) {
            BAIDU_DESKTOP_QR_URL
        } else {
            startUrl
        }
        activeUrl = nextUrl
        isLoading = true
        loadProgress = 15
        clearHistoryOnNextFinish = true
        applyWebViewModeSettings(view.settings, isBaidu = true, baiduTab = baiduTab)
        view.stopLoading()
        view.loadUrl(nextUrl)
    }

    // Poll Baidu CookieManager every 850ms while in WebView tabs: only auto-sync once a fresh
    // BDUSS arrives AND navigation has left the Baidu Passport login form URL.
    LaunchedEffect(isBaidu) {
        if (!isBaidu) return@LaunchedEffect
        while (isActive && !autoSynced) {
            delay(850L)
            if (baiduTab != BaiduLoginTab.PASTE_TOKEN && !autoSynced && !syncing) {
                val tabStart = if (baiduTab == BaiduLoginTab.QR_SCAN) {
                    BAIDU_DESKTOP_QR_URL
                } else {
                    startUrl
                }
                val merged = collectMergedCookies(
                    isBaidu = true,
                    startUrl = tabStart,
                    activeUrl = activeUrl,
                )
                val curToken = extractBaiduBdussToken(merged)
                if (curToken != null &&
                    curToken != initialBaiduToken &&
                    !isBaiduPassportLoginUrl(activeUrl)
                ) {
                    autoSynced = true
                    statusError = null
                    autoSyncNotice = "已识别百度网盘登录状态，正在同步..."
                    syncing = true
                    onCookiesExtracted(merged)
                }
            }
        }
    }

    // Top-level safety disposal when the entire overlay closes
    DisposableEffect(Unit) {
        onDispose {
            val view = webViewRef
            webViewRef = null
            if (view != null) {
                destroyWebViewCompletely(view)
            }
        }
    }

    Surface(
        modifier = Modifier
            .fillMaxSize()
            .zIndex(100f)
            .background(DapColors.bg)
            .statusBarsPadding()
            .navigationBarsPadding()
            .imePadding(),
        color = DapColors.surface,
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            // Slim single-line header bar (maximizes 375x667dp WebView viewport; zero raw site hostnames)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(DapColors.elevated)
                    .padding(horizontal = 10.dp, vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Lock,
                    contentDescription = null,
                    tint = DapColors.emerald,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(modifier = Modifier.width(7.dp))
                Text(
                    text = dialogTitle,
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (!isPasteTab) {
                    IconButton(
                        onClick = { webViewRef?.reload() },
                        modifier = Modifier.size(44.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Refresh,
                            contentDescription = "刷新",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }
                IconButton(
                    onClick = onDismiss,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = "关闭",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }

            // Slim 3-tab Baidu login mode switcher (Account/SMS · Phone QR Scan · Paste BDUSS)
            if (isBaidu) {
                HorizontalDivider(thickness = 0.5.dp, color = DapColors.border)
                BaiduLoginModePillSwitcher(
                    activeTab = baiduTab,
                    onSelectTab = { nextTab ->
                        if (baiduTab != nextTab) {
                            baiduTab = nextTab
                            statusError = null
                        }
                    },
                )
            }

            if (!isPasteTab && isLoading && loadProgress in 1..99) {
                LinearProgressIndicator(
                    progress = { loadProgress / 100f },
                    color = DapColors.gold,
                    trackColor = DapColors.bg,
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(2.dp),
                )
            } else {
                HorizontalDivider(thickness = 1.dp, color = DapColors.border)
            }

            if (isPasteTab) {
                // Pure Compose BDUSS / Cookie paste panel (WebView unmounted so native Compose IME works 100%)
                BaiduPasteCredentialPanel(
                    pastedInput = pastedCredential,
                    onInputChange = {
                        pastedCredential = it
                        statusError = null
                    },
                    syncing = syncing,
                    statusError = statusError,
                    autoSyncNotice = autoSyncNotice,
                    onReadClipboard = {
                        val clip = readClipboardText(context)
                        if (clip.isBlank()) {
                            statusError = "系统剪贴板为空，请先复制 BDUSS 或完整 Cookie 字符串"
                        } else {
                            pastedCredential = clip
                            statusError = null
                        }
                    },
                    onSaveEncrypted = {
                        val normalized = normalizeBaiduPasteInput(pastedCredential)
                        if (!hasValidBaiduBduss(normalized)) {
                            autoSyncNotice = null
                            statusError = "未检测到有效 BDUSS 凭证（长度需 ≥ 16 位），请粘贴裸 BDUSS 值或包含 BDUSS=... 的 Cookie"
                        } else {
                            statusError = null
                            autoSyncNotice = "已识别百度网盘登录状态，正在同步..."
                            syncing = true
                            onCookiesExtracted(normalized)
                        }
                    },
                    onCancel = onDismiss,
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                )
            } else {
                // Unmount & destroy WebView cleanly whenever leaving WebView tabs (e.g. entering Paste tab)
                DisposableEffect(Unit) {
                    onDispose {
                        val view = webViewRef
                        webViewRef = null
                        if (view != null) {
                            destroyWebViewCompletely(view)
                        }
                    }
                }

                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth()
                        .background(DapColors.bg),
                ) {
                    AndroidView(
                        modifier = Modifier.fillMaxSize(),
                        factory = { ctx ->
                            val initialLoadUrl = when {
                                !isBaidu -> startUrl
                                baiduTab == BaiduLoginTab.QR_SCAN -> BAIDU_DESKTOP_QR_URL
                                else -> startUrl
                            }
                            lastLoadedBaiduTab = baiduTab
                            activeUrl = initialLoadUrl

                            WebView(ctx).apply {
                                val webView = this
                                layoutParams = ViewGroup.LayoutParams(
                                    ViewGroup.LayoutParams.MATCH_PARENT,
                                    ViewGroup.LayoutParams.MATCH_PARENT,
                                )
                                isFocusable = true
                                isFocusableInTouchMode = true
                                requestFocus(View.FOCUS_DOWN)
                                setOnTouchListener { v, event ->
                                    if ((event.action == MotionEvent.ACTION_DOWN || event.action == MotionEvent.ACTION_UP) && !v.hasFocus()) {
                                        v.requestFocus()
                                    }
                                    false
                                }

                                applyWebViewModeSettings(
                                    webSettings = settings,
                                    isBaidu = isBaidu,
                                    baiduTab = baiduTab,
                                )

                                CookieManager.getInstance().apply {
                                    setAcceptCookie(true)
                                    setAcceptThirdPartyCookies(webView, true)
                                }
                                webChromeClient = object : WebChromeClient() {
                                    override fun onProgressChanged(view: WebView?, newProgress: Int) {
                                        loadProgress = newProgress
                                        isLoading = newProgress < 100
                                    }
                                }
                                webViewClient = object : WebViewClient() {
                                    override fun shouldOverrideUrlLoading(
                                        view: WebView?,
                                        request: WebResourceRequest?,
                                    ): Boolean {
                                        val next = request?.url?.toString() ?: return false
                                        if (next.startsWith("http://") || next.startsWith("https://")) {
                                            activeUrl = next
                                            return false
                                        }
                                        // Block bdnetdisk:// / intent:// / market:// App-download hijacks
                                        return true
                                    }

                                    override fun onPageStarted(view: WebView?, url: String?, favicon: Bitmap?) {
                                        isLoading = true
                                        if (!url.isNullOrBlank()) {
                                            activeUrl = url
                                        }
                                    }

                                    override fun doUpdateVisitedHistory(
                                        view: WebView?,
                                        url: String?,
                                        isReload: Boolean,
                                    ) {
                                        super.doUpdateVisitedHistory(view, url, isReload)
                                        if (!url.isNullOrBlank()) {
                                            activeUrl = url
                                        }
                                    }

                                    override fun onPageFinished(view: WebView?, url: String?) {
                                        isLoading = false
                                        loadProgress = 100
                                        if (!url.isNullOrBlank()) {
                                            activeUrl = url
                                        }
                                        if (clearHistoryOnNextFinish) {
                                            clearHistoryOnNextFinish = false
                                            runCatching { view?.clearHistory() }
                                        }
                                    }
                                }
                                webViewRef = this
                                loadUrl(initialLoadUrl)
                            }
                        },
                    )
                }

                HorizontalDivider(thickness = 1.dp, color = DapColors.border)

                // Slim footer status + manual confirm button (keeps Baidu blue submit button 100% above fold)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(DapColors.elevated)
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    val activeHint = when {
                        isBaidu && baiduTab == BaiduLoginTab.QR_SCAN ->
                            "请使用手机「百度网盘 App」扫码（支持双指缩放），确认后自动识别保存"
                        else -> dialogHint
                    }

                    when {
                        statusError != null -> {
                            Text(
                                text = statusError.orEmpty(),
                                color = DapColors.danger,
                                fontSize = 11.sp,
                                lineHeight = 15.sp,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        autoSyncNotice != null -> {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.CheckCircle,
                                    contentDescription = null,
                                    tint = DapColors.emerald,
                                    modifier = Modifier.size(13.dp),
                                )
                                Text(
                                    text = autoSyncNotice.orEmpty(),
                                    color = DapColors.emerald,
                                    fontSize = 11.sp,
                                    lineHeight = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                        else -> {
                            Text(
                                text = activeHint,
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                lineHeight = 15.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        OutlinedButton(
                            onClick = onDismiss,
                            border = BorderStroke(1.dp, DapColors.border),
                            shape = RoundedCornerShape(8.dp),
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .weight(0.32f),
                        ) {
                            Text(
                                text = "取消",
                                color = DapColors.textSecondary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Button(
                            onClick = {
                                val merged = collectMergedCookies(
                                    isBaidu = isBaidu,
                                    startUrl = currentTabStartUrl,
                                    activeUrl = activeUrl,
                                )
                                val curToken = if (isBaidu) extractBaiduBdussToken(merged) else null
                                val stillOnUnauthenticatedBaiduLogin = isBaidu &&
                                    (curToken == null ||
                                        (isBaiduPassportLoginUrl(activeUrl) && curToken == initialBaiduToken))

                                if (stillOnUnauthenticatedBaiduLogin) {
                                    autoSyncNotice = null
                                    webViewRef?.evaluateJavascript(SCROLL_BAIDU_SUBMIT_INTO_VIEW_JS, null)
                                    statusError = "尚未检测到百度登录态 (BDUSS)：请先在上方网页内输入密码并点击蓝色「登录」按钮（登录成功后自动识别保存）"
                                } else if (!isBaidu && merged.isBlank()) {
                                    autoSyncNotice = null
                                    statusError = "尚未检测到官网登录会话，请先在网页内完成账号登录"
                                } else {
                                    statusError = null
                                    autoSyncNotice = if (isBaidu) {
                                        "已识别百度网盘登录状态，正在同步..."
                                    } else {
                                        "正在校验并同步登录状态..."
                                    }
                                    syncing = true
                                    onCookiesExtracted(merged)
                                }
                            },
                            enabled = !syncing,
                            colors = ButtonDefaults.buttonColors(
                                containerColor = DapColors.gold,
                                contentColor = DapColors.bg,
                                disabledContainerColor = DapColors.goldMuted,
                                disabledContentColor = DapColors.gold,
                            ),
                            shape = RoundedCornerShape(8.dp),
                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .weight(0.68f),
                        ) {
                            Text(
                                text = if (syncing) "正在同步凭证..." else "确认已登录并同步凭证",
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun BaiduLoginModePillSwitcher(
    activeTab: BaiduLoginTab,
    onSelectTab: (BaiduLoginTab) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface)
            .padding(horizontal = 10.dp, vertical = 2.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        for (tab in BaiduLoginTab.entries) {
            val selected = tab == activeTab
            val shape = RoundedCornerShape(7.dp)
            val bgColor = if (selected) DapColors.goldMuted else DapColors.bg
            val borderColor = if (selected) DapColors.gold else DapColors.border
            val textColor = if (selected) DapColors.gold else DapColors.textSecondary

            Box(
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 44.dp)
                    .clip(shape)
                    .clickable { onSelectTab(tab) },
                contentAlignment = Alignment.Center,
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 34.dp)
                        .background(bgColor, shape)
                        .border(1.dp, borderColor, shape)
                        .padding(horizontal = 4.dp, vertical = 4.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = tab.label,
                        color = textColor,
                        fontSize = 11.sp,
                        fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                        textAlign = TextAlign.Center,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

@Composable
private fun BaiduPasteCredentialPanel(
    pastedInput: String,
    onInputChange: (String) -> Unit,
    syncing: Boolean,
    statusError: String?,
    autoSyncNotice: String?,
    onReadClipboard: () -> Unit,
    onSaveEncrypted: () -> Unit,
    onCancel: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .background(DapColors.surface)
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 12.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(8.dp),
            color = DapColors.elevated,
            border = BorderStroke(1.dp, DapColors.border),
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 11.dp, vertical = 9.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = "手动粘贴 BDUSS / Cookie 凭证",
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = "支持粘贴 BDUSS 或完整 Cookie 字符串",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    lineHeight = 16.sp,
                )
            }
        }

        OutlinedTextField(
            value = pastedInput,
            onValueChange = onInputChange,
            placeholder = {
                Text(
                    text = "粘贴 BDUSS 值或完整 Cookie 字符串...",
                    color = DapColors.textMuted,
                    fontSize = 12.sp,
                )
            },
            trailingIcon = if (pastedInput.isNotEmpty()) {
                {
                    IconButton(
                        onClick = { onInputChange("") },
                        modifier = Modifier.size(44.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "清空",
                            tint = DapColors.textMuted,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }
            } else {
                null
            },
            minLines = 4,
            maxLines = 7,
            textStyle = TextStyle(
                fontFamily = FontFamily.Monospace,
                fontSize = 12.sp,
                lineHeight = 16.sp,
                color = DapColors.textPrimary,
                fontFeatureSettings = TABULAR_NUMS_FEATURE,
            ),
            colors = OutlinedTextFieldDefaults.colors(
                focusedBorderColor = DapColors.gold,
                unfocusedBorderColor = DapColors.border,
                focusedContainerColor = DapColors.bg,
                unfocusedContainerColor = DapColors.bg,
                focusedTextColor = DapColors.textPrimary,
                unfocusedTextColor = DapColors.textPrimary,
                cursorColor = DapColors.gold,
            ),
            shape = RoundedCornerShape(8.dp),
            modifier = Modifier.fillMaxWidth(),
        )

        if (statusError != null) {
            Text(
                text = statusError,
                color = DapColors.danger,
                fontSize = 11.sp,
                lineHeight = 15.sp,
            )
        } else if (autoSyncNotice != null) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.CheckCircle,
                    contentDescription = null,
                    tint = DapColors.emerald,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = autoSyncNotice,
                    color = DapColors.emerald,
                    fontSize = 11.sp,
                    lineHeight = 15.sp,
                    fontWeight = FontWeight.Medium,
                )
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedButton(
                onClick = onReadClipboard,
                border = BorderStroke(1.dp, DapColors.border),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .weight(0.42f),
            ) {
                Text(
                    text = "读取剪贴板",
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Button(
                onClick = onSaveEncrypted,
                enabled = !syncing,
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.gold,
                    contentColor = DapColors.bg,
                    disabledContainerColor = DapColors.goldMuted,
                    disabledContentColor = DapColors.gold,
                ),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .weight(0.58f),
            ) {
                Text(
                    text = if (syncing) "正在保存..." else "保存凭证",
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        OutlinedButton(
            onClick = onCancel,
            border = BorderStroke(1.dp, DapColors.borderSubtle),
            shape = RoundedCornerShape(8.dp),
            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp),
        ) {
            Text(
                text = "取消并返回",
                color = DapColors.textSecondary,
                fontSize = 12.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

private fun applyWebViewModeSettings(
    webSettings: WebSettings,
    isBaidu: Boolean,
    baiduTab: BaiduLoginTab,
) {
    val isDesktopQr = isBaidu && baiduTab == BaiduLoginTab.QR_SCAN
    webSettings.apply {
        javaScriptEnabled = true
        domStorageEnabled = true
        databaseEnabled = false
        useWideViewPort = true
        loadWithOverviewMode = true
        textZoom = 92
        setSupportZoom(true)
        builtInZoomControls = isDesktopQr
        displayZoomControls = false
        cacheMode = WebSettings.LOAD_DEFAULT
        mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
        userAgentString = if (isDesktopQr) DESKTOP_CHROME_UA else MOBILE_CHROME_UA
    }
}

private fun isBaiduPassportLoginUrl(url: String): Boolean {
    val lower = url.trim().lowercase(Locale.US)
    if (lower.isEmpty()) return false
    val host = runCatching { Uri.parse(lower).host.orEmpty() }.getOrDefault("")
    return host.contains("wappass.baidu.com") ||
        host.contains("passport.baidu.com") ||
        lower.contains("wappass.baidu.com") ||
        lower.contains("passport.baidu.com") ||
        lower.contains("?login")
}

private fun resolveBaiduMobileStartUrl(initialUrlOverride: String?): String {
    val candidate = initialUrlOverride?.trim().orEmpty()
    if (candidate.isEmpty()) return BAIDU_MOBILE_PASSPORT_URL
    val normalized = candidate.trimEnd('/').lowercase(Locale.US)
    if (normalized == "https://pan.baidu.com" || normalized == "http://pan.baidu.com") {
        return BAIDU_MOBILE_PASSPORT_URL
    }
    return candidate
}

private fun readClipboardText(context: Context): String {
    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return ""
    val clip = cm.primaryClip ?: return ""
    if (clip.itemCount <= 0) return ""
    return clip.getItemAt(0)?.coerceToText(context)?.toString()?.trim().orEmpty()
}

private fun normalizeBaiduPasteInput(rawInput: String): String {
    var cleaned = rawInput.trim().replace(COOKIE_HEADER_PREFIX_RE, "").trim()
    if (cleaned.length >= 2 &&
        ((cleaned.startsWith('"') && cleaned.endsWith('"')) ||
            (cleaned.startsWith('\'') && cleaned.endsWith('\'')))
    ) {
        cleaned = cleaned.substring(1, cleaned.length - 1).trim()
    }
    if (cleaned.isEmpty()) return ""

    // Handle multiline pastes: if it contains BDUSS= / BDUSS_BFESS= pairs across lines, join by "; ";
    // otherwise collapse line-wrapped bare BDUSS characters.
    val hasExplicitBdussKey = cleaned.contains("BDUSS=", ignoreCase = true) ||
        cleaned.contains("BDUSS_BFESS=", ignoreCase = true)
    cleaned = if (hasExplicitBdussKey) {
        cleaned.lines()
            .map { it.trim().trimEnd(';') }
            .filter { it.isNotEmpty() }
            .joinToString("; ")
    } else {
        cleaned.replace("\r", "").replace("\n", "").trim()
    }

    if (hasValidBaiduBduss(cleaned)) {
        val parsed = parseCookieMap(cleaned)
        if (!parsed.keys.any { it.equals("BDUSS", ignoreCase = true) }) {
            val bfess = parsed.entries
                .firstOrNull { it.key.equals("BDUSS_BFESS", ignoreCase = true) }
                ?.value
            if (!bfess.isNullOrBlank()) {
                parsed["BDUSS"] = bfess
                return parsed.entries.joinToString("; ") { (k, v) -> "$k=$v" }
            }
        }
        return cleaned
    }

    // Bare BDUSS value (note: Base64 BDUSS tokens may end with '=' padding, so check leading key pattern)
    if (!cleaned.contains(';') &&
        !cleaned.contains(' ') &&
        cleaned.length >= 16 &&
        !LEADING_COOKIE_KEY_RE.containsMatchIn(cleaned)
    ) {
        return "BDUSS=$cleaned"
    }

    return cleaned
}

private fun parseCookieMap(mergedCookies: String): LinkedHashMap<String, String> {
    val map = LinkedHashMap<String, String>()
    if (mergedCookies.isBlank()) return map
    mergedCookies.split(';').forEach { part ->
        val trimmed = part.trim()
        val eqIdx = trimmed.indexOf('=')
        if (eqIdx > 0) {
            val name = trimmed.substring(0, eqIdx).trim()
            val value = trimmed.substring(eqIdx + 1).trim()
            if (name.isNotEmpty() && value.isNotEmpty()) {
                map[name] = value
            }
        }
    }
    return map
}

private fun extractBaiduBdussToken(mergedCookies: String): String? {
    val cookies = parseCookieMap(mergedCookies)
    val bduss = cookies.entries
        .firstOrNull { it.key.equals("BDUSS", ignoreCase = true) }
        ?.value
        ?.trim()
        .orEmpty()
    if (bduss.length >= 16) return bduss

    val bfess = cookies.entries
        .firstOrNull { it.key.equals("BDUSS_BFESS", ignoreCase = true) }
        ?.value
        ?.trim()
        .orEmpty()
    if (bfess.length >= 16) return bfess

    return null
}

private fun hasValidBaiduBduss(mergedCookies: String): Boolean {
    return extractBaiduBdussToken(mergedCookies) != null
}

private fun collectMergedCookies(
    isBaidu: Boolean,
    startUrl: String,
    activeUrl: String,
): String {
    val manager = CookieManager.getInstance()
    runCatching { manager.flush() }

    val candidateUrls = buildList {
        if (isBaidu) {
            addAll(BAIDU_COOKIE_ORIGINS)
        }
        if (startUrl.startsWith("http://") || startUrl.startsWith("https://")) {
            add(startUrl)
        }
        if ((activeUrl.startsWith("http://") || activeUrl.startsWith("https://")) && activeUrl != startUrl) {
            add(activeUrl)
        }
    }

    val merged = LinkedHashMap<String, String>()
    for (url in candidateUrls) {
        val raw = runCatching { manager.getCookie(url) }.getOrNull().orEmpty()
        if (raw.isBlank()) continue
        raw.split(';').forEach { part ->
            val trimmed = part.trim()
            val eqIdx = trimmed.indexOf('=')
            if (eqIdx > 0) {
                val name = trimmed.substring(0, eqIdx).trim()
                val value = trimmed.substring(eqIdx + 1).trim()
                if (name.isNotEmpty() && value.isNotEmpty()) {
                    merged[name] = value
                }
            }
        }
    }

    // Ensure standard BDUSS key is populated if Baidu Passport only emitted BDUSS_BFESS
    if (isBaidu && !merged.keys.any { it.equals("BDUSS", ignoreCase = true) }) {
        val bfess = merged.entries
            .firstOrNull { it.key.equals("BDUSS_BFESS", ignoreCase = true) && it.value.length >= 16 }
            ?.value
        if (!bfess.isNullOrBlank()) {
            merged["BDUSS"] = bfess
        }
    }

    return merged.entries.joinToString("; ") { (k, v) -> "$k=$v" }
}

private fun destroyWebViewCompletely(webView: WebView) {
    runCatching { CookieManager.getInstance().flush() }
    runCatching { webView.stopLoading() }
    runCatching { webView.loadUrl("about:blank") }
    runCatching { webView.onPause() }
    runCatching { webView.clearHistory() }
    runCatching { webView.clearFormData() }
    runCatching { webView.webChromeClient = null }
    runCatching { webView.webViewClient = WebViewClient() }
    runCatching { (webView.parent as? ViewGroup)?.removeView(webView) }
    runCatching { webView.removeAllViews() }
    runCatching { webView.destroy() }
}
