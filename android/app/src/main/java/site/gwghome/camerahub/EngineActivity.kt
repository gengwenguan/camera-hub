package site.gwghome.camerahub

import android.Manifest
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.InputType
import android.view.View
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.io.RandomAccessFile
import java.text.DateFormat
import java.util.Date
import java.util.concurrent.Executors

class EngineActivity : HubActivity() {
    private lateinit var ui: NativeUi
    private lateinit var config: EngineConfig
    private lateinit var state: EngineState
    private lateinit var status: TextView
    private lateinit var statusBadge: TextView
    private lateinit var recoveryDetail: TextView
    private lateinit var recoveryHintText: TextView
    private lateinit var recoveryHintToggle: Button
    private lateinit var features: LinearLayout
    private lateinit var resumeVoice: Button
    private lateinit var autoRecovery: CheckBox
    private lateinit var startOnBoot: CheckBox
    private lateinit var port: EditText
    private lateinit var savePort: Button
    private lateinit var start: Button
    private lateinit var stop: Button
    private lateinit var openWeb: Button
    private val handler = Handler(Looper.getMainLooper())
    private val checks = Executors.newSingleThreadExecutor()
    private var visible = false
    private var collecting = false
    private var recoveryHintExpanded = false
    private var refreshGeneration = 0
    private var lastRenderedRows: List<Feature> = emptyList()
    private val refresh = object : Runnable {
        override fun run() {
            refreshState()
            handler.postDelayed(this, 2000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ui = NativeUi(this)
        config = EngineConfig(this)
        state = EngineState(this)
        recoveryHintExpanded = savedInstanceState?.getBoolean("hint_expanded", false) ?: false

        val wrapper = ui.column(16)
        ui.topBar(
            wrapper,
            getString(R.string.local_settings),
            onBack = { finish() },
            trailingLabel = getString(R.string.engine_logs_short),
            onTrailing = { showLogs() },
        )
        ui.text(wrapper, getString(R.string.engine_description), 13f, muted = true)

        val serviceCard = ui.card(wrapper)
        val statusRow = ui.row()
        status = TextView(this).apply {
            text = getString(R.string.engine_stopped)
            textSize = 16f
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setTextColor(ui.color(R.color.ink))
        }
        statusRow.addView(status, LinearLayout.LayoutParams(0, -2, 1f))
        statusBadge = ui.pill(getString(R.string.engine_stopped_short), R.color.warning, R.color.soft_warning)
        statusRow.addView(statusBadge, LinearLayout.LayoutParams(-2, -2).apply { marginStart = ui.dp(8) })
        serviceCard.addView(statusRow, LinearLayout.LayoutParams(-1, -2).apply { bottomMargin = ui.dp(10) })

        ui.text(serviceCard, getString(R.string.engine_port), 13f, muted = true)
        val portRow = ui.row()
        port = EditText(this).apply {
            id = View.generateViewId()
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_NUMBER
            textSize = 15f
            minHeight = ui.dp(44)
            setPadding(ui.dp(12), ui.dp(8), ui.dp(12), ui.dp(8))
            background = ui.shape(R.color.canvas, 10, R.color.divider)
            setTextColor(ui.color(R.color.ink))
            setText(savedInstanceState?.getString("port") ?: config.port.toString())
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
        }
        portRow.addView(port, LinearLayout.LayoutParams(0, -2, 1f))
        savePort = ui.compactButton(getString(R.string.engine_save_port)) {
            if (persistPort()) {
                Toast.makeText(this, R.string.engine_port_saved, Toast.LENGTH_SHORT).show()
                refreshState()
            }
        }
        portRow.addView(savePort, LinearLayout.LayoutParams(-2, -2).apply { marginStart = ui.dp(8) })
        serviceCard.addView(portRow, LinearLayout.LayoutParams(-1, -2).apply { bottomMargin = ui.dp(8) })

        ui.text(serviceCard, getString(R.string.engine_access_hint), 12f, muted = true)

        start = ui.button(serviceCard, getString(R.string.engine_start), primary = true) { startEngine() }
        stop = ui.button(serviceCard, getString(R.string.engine_stop), danger = true) { confirmStop() }
        openWeb = ui.button(serviceCard, getString(R.string.local_manage)) {
            if (!EngineService.active) return@button
            runCatching {
                startForegroundService(
                    Intent(this, EngineService::class.java).setAction(EngineService.RESUME_VOICE),
                )
            }
            openBrowser(config.url)
        }
        val rowActions = ui.row()
        val changePwdBtn = ui.compactButton(getString(R.string.engine_change_password)) {
            LocalPassword.show(this)
        }
        val logsBtn = ui.compactButton(getString(R.string.engine_logs)) { showLogs() }
        rowActions.addView(changePwdBtn, LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = ui.dp(6) })
        rowActions.addView(logsBtn, LinearLayout.LayoutParams(0, -2, 1f).apply { marginStart = ui.dp(6) })
        serviceCard.addView(rowActions, LinearLayout.LayoutParams(-1, -2).apply { topMargin = ui.dp(10) })

        val recoveryCard = ui.card(wrapper)
        ui.text(recoveryCard, getString(R.string.engine_recovery_title), 17f, bold = true)
        autoRecovery = CheckBox(this).apply {
            setText(R.string.engine_auto_recovery)
            setTextColor(ui.color(R.color.ink))
            isChecked = state.policy.enabled
            recoveryCard.addView(this)
        }
        startOnBoot = CheckBox(this).apply {
            setText(R.string.engine_start_on_boot)
            setTextColor(ui.color(R.color.ink))
            isChecked = state.policy.bootEnabled
            isEnabled = autoRecovery.isChecked
            recoveryCard.addView(this)
        }
        autoRecovery.setOnCheckedChangeListener { _, checked ->
            state.update { it.copy(enabled = checked) }
            startOnBoot.isEnabled = checked
            notifyPolicyChanged()
        }
        startOnBoot.setOnCheckedChangeListener { _, checked ->
            state.update { it.copy(bootEnabled = checked) }
        }
        recoveryDetail = ui.text(recoveryCard, getString(R.string.engine_stopped), 13f, muted = true)
        recoveryHintText = ui.text(recoveryCard, getString(R.string.engine_background_hint), 12f, muted = true)
        recoveryHintToggle = ui.compactButton("") {
            recoveryHintExpanded = !recoveryHintExpanded
            updateRecoveryHint()
        }
        recoveryCard.addView(recoveryHintToggle, LinearLayout.LayoutParams(-2, -2).apply { topMargin = ui.dp(6) })
        updateRecoveryHint()

        features = ui.column()
        wrapper.addView(features, LinearLayout.LayoutParams(-1, -2))

        val shortcutsCard = ui.card(wrapper)
        ui.text(shortcutsCard, getString(R.string.engine_section_shortcuts), 16f, bold = true)
        resumeVoice = ui.button(shortcutsCard, getString(R.string.engine_resume_voice)) { requestMicrophoneFix() }
        ui.button(shortcutsCard, getString(R.string.engine_notification_settings)) { openNotificationFix() }
        ui.button(shortcutsCard, getString(R.string.engine_battery_settings)) {
            openSettings(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
        }
        ui.button(shortcutsCard, getString(R.string.engine_tts_settings)) {
            openSettings(Intent("com.android.settings.TTS_SETTINGS"))
        }
        ui.button(shortcutsCard, getString(R.string.engine_app_settings)) { openSettings(appSettings()) }
        ui.text(shortcutsCard, getString(R.string.engine_models_hint), 12f, muted = true)

        val scroll = ui.scroll(wrapper).apply { id = R.id.root }
        setContentView(scroll)
        fitSystemBars()
    }

    private fun updateRecoveryHint() {
        recoveryHintText.visibility = if (recoveryHintExpanded) View.VISIBLE else View.GONE
        recoveryHintToggle.text = getString(
            if (recoveryHintExpanded) R.string.engine_recovery_hint_hide else R.string.engine_recovery_hint_show,
        )
    }

    private fun confirmStop() {
        AlertDialog.Builder(this)
            .setTitle(R.string.engine_stop_title)
            .setMessage(R.string.engine_stop_message)
            .setNegativeButton("取消", null)
            .setPositiveButton(R.string.engine_stop) { _, _ ->
                // Persist first: stopping during a pending system restart must cancel it too.
                state.update { it.manualStop() }
                if (EngineService.active) {
                    startService(Intent(this, EngineService::class.java).setAction(EngineService.STOP))
                } else {
                    state.recordStatus("本机服务已停止")
                }
                refreshState()
            }
            .show()
    }

    private fun refreshState() {
        val running = EngineService.active
        val policy = state.policy
        status.text = if (running) EngineService.status else if (policy.desiredRunning) {
            getString(R.string.engine_previous_status, state.status)
        } else {
            state.status
        }
        statusBadge.text = getString(if (running) R.string.engine_running_short else R.string.engine_stopped_short)
        statusBadge.setTextColor(ui.color(if (running) R.color.accent else R.color.warning))
        statusBadge.background = ui.shape(
            if (running) R.color.soft_accent else R.color.soft_warning,
            99,
            if (running) R.color.soft_accent else R.color.soft_warning,
        )
        start.isEnabled = !running
        stop.isEnabled = running || policy.desiredRunning
        openWeb.isEnabled = running
        port.isEnabled = !running
        savePort.isEnabled = !running
        resumeVoice.isEnabled = running
        startOnBoot.isEnabled = policy.enabled
        val failure = state.lastFailure
        recoveryDetail.text = buildString {
            append("连续恢复次数：${policy.attempts}/${RecoveryPolicy.MAX_ATTEMPTS}")
            if (policy.attempts >= RecoveryPolicy.MAX_ATTEMPTS) append(" · 故障后需手动启动")
            if (!policy.desiredRunning) append("\n当前未请求运行，不会自动恢复")
            if (failure.isNotEmpty()) {
                append("\n最近异常（${DateFormat.getDateTimeInstance().format(Date(state.lastFailureAt))}）：\n$failure")
            }
        }
        refreshFeatures()
    }

    private fun refreshFeatures() {
        if (!visible || collecting) return
        collecting = true
        val generation = refreshGeneration
        checks.execute {
            val rows = runCatching { FeatureStatus.collect(applicationContext, config) }.getOrElse {
                listOf(Feature("状态检查失败", it.message.orEmpty(), true, FeatureGroup.CORE))
            }
            handler.post {
                collecting = false
                if (visible && !isDestroyed && generation == refreshGeneration) {
                    if (rows != lastRenderedRows) {
                        lastRenderedRows = rows
                        showFeatures(rows)
                    }
                }
            }
        }
    }

    private fun showFeatures(rows: List<Feature>) {
        features.removeAllViews()
        val attentionRows = rows.filter { it.attention }
        val coreOk = rows.filter { !it.attention && it.group == FeatureGroup.CORE }
        val compOk = rows.filter { !it.attention && it.group == FeatureGroup.COMPONENTS }

        if (attentionRows.isNotEmpty()) {
            addSectionHeader(getString(R.string.engine_section_attention, attentionRows.size), R.color.warning)
            attentionRows.forEach { addFeatureCard(it, warning = true) }
        }
        if (coreOk.isNotEmpty()) {
            addSectionHeader(getString(R.string.engine_section_core), R.color.ink)
            coreOk.forEach { addFeatureCard(it, warning = false) }
        }
        if (compOk.isNotEmpty()) {
            addSectionHeader(getString(R.string.engine_section_components), R.color.ink)
            compOk.forEach { addFeatureCard(it, warning = false) }
        }
    }

    private fun addSectionHeader(label: String, colorRes: Int) {
        TextView(this).apply {
            text = label
            textSize = 15f
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setTextColor(ui.color(colorRes))
            setPadding(ui.dp(2), ui.dp(6), 0, ui.dp(8))
            features.addView(this, LinearLayout.LayoutParams(-1, -2))
        }
    }

    private fun addFeatureCard(feature: Feature, warning: Boolean) {
        val fill = if (warning) R.color.soft_warning else R.color.surface
        val stroke = if (warning) R.color.warning else R.color.divider
        val card = ui.card(features, fill, stroke)
        val topRow = ui.row()
        val title = TextView(this).apply {
            text = feature.title
            textSize = 14f
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setTextColor(ui.color(if (warning) R.color.warning else R.color.ink))
        }
        topRow.addView(title, LinearLayout.LayoutParams(0, -2, 1f))
        val actionLabel = actionLabelFor(feature.actionKey, warning)
        if (actionLabel != null && feature.actionKey != null) {
            val btn = ui.compactButton(actionLabel) { handleFeatureAction(feature.actionKey) }
            topRow.addView(btn, LinearLayout.LayoutParams(-2, -2).apply { marginStart = ui.dp(8) })
        }
        card.addView(topRow, LinearLayout.LayoutParams(-1, -2))
        ui.text(card, feature.detail, 13f, muted = !warning).apply {
            if (warning) setTextColor(ui.color(R.color.ink))
        }
        if (feature.actionKey == "copy_network") {
            card.setOnClickListener { copyFirstAccessUrl() }
        }
    }

    private fun actionLabelFor(actionKey: String?, warning: Boolean): String? = when (actionKey) {
        "mic" -> if (warning) getString(R.string.engine_action_fix_mic) else null
        "notifications" -> if (warning) getString(R.string.engine_action_fix_notify) else null
        "battery" -> if (warning) getString(R.string.engine_action_fix_battery) else null
        "tts" -> if (warning) getString(R.string.engine_action_fix_tts) else null
        "copy_network" -> getString(R.string.engine_action_copy_ip)
        else -> null
    }

    private fun handleFeatureAction(actionKey: String) {
        when (actionKey) {
            "mic" -> requestMicrophoneFix()
            "notifications" -> openNotificationFix()
            "battery" -> openSettings(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
            "tts" -> openSettings(Intent("com.android.settings.TTS_SETTINGS"))
            "copy_network" -> copyFirstAccessUrl()
        }
    }

    private fun copyFirstAccessUrl() {
        val urls = config.accessUrls(this)
        if (urls.isEmpty()) return
        if (urls.size == 1) {
            val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
            cm.setPrimaryClip(ClipData.newPlainText("camera-hub url", urls.first()))
            Toast.makeText(this, getString(R.string.engine_copied, urls.first()), Toast.LENGTH_SHORT).show()
        } else {
            AlertDialog.Builder(this)
                .setTitle(R.string.engine_choose_address)
                .setItems(urls.toTypedArray()) { _, index ->
                    val url = urls[index]
                    val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    cm.setPrimaryClip(ClipData.newPlainText("camera-hub url", url))
                    Toast.makeText(this, getString(R.string.engine_copied, url), Toast.LENGTH_SHORT).show()
                }
                .setNegativeButton("取消", null)
                .show()
        }
    }

    private fun requestMicrophoneFix() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 21)
        } else {
            launchEngine(EngineService.RESUME_VOICE)
        }
    }

    private fun openNotificationFix() {
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 22)
        } else {
            openSettings(
                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, packageName),
            )
        }
    }

    private fun notifyPolicyChanged() {
        if (EngineService.active) {
            startService(Intent(this, EngineService::class.java).setAction(EngineService.POLICY_CHANGED))
        }
        refreshState()
    }

    private fun appSettings() =
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:$packageName"))

    private fun openSettings(intent: Intent) {
        try {
            startActivity(intent)
        } catch (_: android.content.ActivityNotFoundException) {
            runCatching { startActivity(appSettings()) }
                .onFailure { toast(R.string.engine_settings_missing) }
        }
    }

    private fun persistPort(): Boolean = try {
        config.savePort(port.text.toString().toIntOrNull() ?: 0)
        true
    } catch (error: IllegalArgumentException) {
        Toast.makeText(this, error.message, Toast.LENGTH_LONG).show()
        false
    }

    private fun startEngine() {
        if (!persistPort()) return
        val permissions = mutableListOf<String>()
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            permissions += Manifest.permission.RECORD_AUDIO
        }
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            permissions += Manifest.permission.POST_NOTIFICATIONS
        }
        if (permissions.isEmpty()) launchEngine() else requestPermissions(permissions.toTypedArray(), 20)
    }

    private fun launchEngine(action: String = EngineService.START) {
        if (action == EngineService.RESUME_VOICE && !EngineService.active) return
        try {
            startForegroundService(Intent(this, EngineService::class.java).setAction(action))
            start.isEnabled = false
        } catch (error: RuntimeException) {
            val failure = "系统未允许启动服务：${error.message}"
            state.recordFailure(failure)
            state.recordStatus(failure)
            Toast.makeText(this, failure, Toast.LENGTH_LONG).show()
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == 20) {
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                toast(R.string.engine_no_microphone)
            }
            launchEngine()
        } else if (requestCode == 21) {
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                launchEngine(EngineService.RESUME_VOICE)
            } else {
                toast(R.string.engine_permission_settings_hint)
            }
        } else if (requestCode == 22 &&
            Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            toast(R.string.engine_permission_settings_hint)
            openSettings(
                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, packageName),
            )
        }
    }

    private fun showLogs() {
        checks.execute {
            val logs = runCatching {
                RandomAccessFile(config.log, "r").use {
                    val length = minOf(it.length(), 32_000L).toInt()
                    it.seek(it.length() - length)
                    ByteArray(length).also(it::readFully).toString(Charsets.UTF_8)
                }
            }.getOrElse { getString(R.string.engine_no_logs) }
            handler.post {
                if (isFinishing || isDestroyed) return@post
                val text = TextView(this).apply {
                    this.text = logs
                    textSize = 11.5f
                    typeface = Typeface.MONOSPACE
                    setTextColor(ui.color(R.color.ink))
                    setTextIsSelectable(true)
                    setPadding(ui.dp(14), ui.dp(10), ui.dp(14), ui.dp(10))
                }
                val scroll = ScrollView(this).apply {
                    addView(text)
                    post { fullScroll(View.FOCUS_DOWN) }
                }
                AlertDialog.Builder(this)
                    .setTitle(R.string.engine_logs)
                    .setView(scroll)
                    .setNeutralButton(R.string.engine_copy_logs) { _, _ ->
                        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        cm.setPrimaryClip(ClipData.newPlainText("camera-hub logs", logs))
                        Toast.makeText(this, R.string.engine_logs_copied, Toast.LENGTH_SHORT).show()
                    }
                    .setPositiveButton(android.R.string.ok, null)
                    .show()
            }
        }
    }

    override fun onResume() {
        super.onResume()
        visible = true
        lastRenderedRows = emptyList()
        handler.removeCallbacks(refresh)
        handler.post(refresh)
    }

    override fun onPause() {
        visible = false
        refreshGeneration++
        handler.removeCallbacks(refresh)
        super.onPause()
    }

    override fun onDestroy() {
        checks.shutdownNow()
        handler.removeCallbacksAndMessages(null)
        super.onDestroy()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        outState.putString("port", port.text.toString())
        outState.putBoolean("hint_expanded", recoveryHintExpanded)
        super.onSaveInstanceState(outState)
    }
}
