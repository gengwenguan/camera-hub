package site.gwghome.camerahub

import android.Manifest
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import java.util.Locale
import java.util.concurrent.Executors

class MainActivity : HubActivity() {
    private lateinit var ui: NativeUi
    private lateinit var config: EngineConfig
    private lateinit var state: EngineState
    private lateinit var statusBadge: TextView
    private lateinit var passwordBanner: LinearLayout
    private lateinit var localStatusTitle: TextView
    private lateinit var localStatusDetail: TextView
    private lateinit var addressBox: LinearLayout
    private lateinit var localAddresses: TextView
    private lateinit var copyAddress: Button
    private lateinit var localManage: Button
    private lateinit var toggleService: Button
    private lateinit var passwordButton: Button
    private lateinit var engineButton: Button
    private lateinit var metricBattery: TextView
    private lateinit var metricTemp: TextView
    private lateinit var metricStorage: TextView
    private lateinit var attentionSummary: TextView

    private val handler = Handler(Looper.getMainLooper())
    private val checks = Executors.newSingleThreadExecutor()
    private var visible = false
    private var checkingAttention = false
    private var lastUrls = emptyList<String>()
    private val refreshRunnable = object : Runnable {
        override fun run() {
            refreshLocalNode()
            handler.postDelayed(this, 2000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        fitSystemBars()
        ui = NativeUi(this)
        config = EngineConfig(this)
        state = EngineState(this)

        statusBadge = findViewById(R.id.local_status_badge)
        passwordBanner = findViewById(R.id.password_banner)
        localStatusTitle = findViewById(R.id.local_status_title)
        localStatusDetail = findViewById(R.id.local_status_detail)
        addressBox = findViewById(R.id.address_box)
        localAddresses = findViewById(R.id.local_addresses)
        copyAddress = findViewById(R.id.local_copy_address)
        localManage = findViewById(R.id.local_manage)
        toggleService = findViewById(R.id.local_toggle_service)
        passwordButton = findViewById(R.id.local_password)
        engineButton = findViewById(R.id.local_engine)
        metricBattery = findViewById(R.id.metric_battery)
        metricTemp = findViewById(R.id.metric_temp)
        metricStorage = findViewById(R.id.metric_storage)
        attentionSummary = findViewById(R.id.attention_summary)

        passwordBanner.background = ui.shape(R.color.soft_warning, 12, R.color.warning)
        addressBox.background = ui.shape(R.color.surface_alt, 10, R.color.divider)
        attentionSummary.background = ui.shape(R.color.soft_warning, 10, R.color.warning)

        styleButton(copyAddress, primary = false)
        styleButton(localManage, primary = true)
        styleButton(passwordButton, primary = false)
        styleButton(engineButton, primary = false)

        passwordBanner.setOnClickListener {
            LocalPassword.show(this) { refreshLocalNode() }
        }
        copyAddress.setOnClickListener { copyAccessUrl() }
        localManage.setOnClickListener { openWebManagement() }
        toggleService.setOnClickListener { onToggleService() }
        passwordButton.setOnClickListener {
            LocalPassword.show(this) { refreshLocalNode() }
        }
        engineButton.setOnClickListener {
            startActivity(Intent(this, EngineActivity::class.java))
        }
        attentionSummary.setOnClickListener {
            startActivity(Intent(this, EngineActivity::class.java))
        }
    }

    private fun styleButton(button: Button, primary: Boolean, danger: Boolean = false) {
        button.stateListAnimator = null
        button.background = ui.buttonBackground(primary, danger)
        button.setTextColor(ui.buttonTextColor(primary, danger))
    }

    override fun onResume() {
        super.onResume()
        visible = true
        handler.removeCallbacks(refreshRunnable)
        handler.post(refreshRunnable)
    }

    override fun onPause() {
        visible = false
        handler.removeCallbacks(refreshRunnable)
        super.onPause()
    }

    override fun onDestroy() {
        checks.shutdownNow()
        handler.removeCallbacksAndMessages(null)
        super.onDestroy()
    }

    private fun refreshLocalNode() {
        val running = EngineService.active
        val desired = state.policy.desiredRunning

        statusBadge.text = getString(if (running) R.string.engine_running_short else R.string.engine_stopped_short)
        statusBadge.setTextColor(getColor(if (running) R.color.accent else R.color.warning))
        statusBadge.background = ui.shape(
            if (running) R.color.soft_accent else R.color.soft_warning,
            99,
            if (running) R.color.soft_accent else R.color.soft_warning,
        )

        passwordBanner.visibility = if (!config.hasCustomPassword) View.VISIBLE else View.GONE

        localStatusTitle.text = if (running) EngineService.status else getString(R.string.engine_stopped)
        localStatusTitle.setTextColor(getColor(if (running) R.color.accent else R.color.warning))
        localStatusDetail.text = if (running) {
            "浏览器登录账号：admin；局域网或本机打开下方地址即可管理。"
        } else {
            getString(R.string.local_node_hint)
        }

        val urls = config.accessUrls(this)
        lastUrls = urls
        localAddresses.text = urls.joinToString("\n")
        copyAddress.isEnabled = urls.isNotEmpty()
        localManage.isEnabled = running

        if (running || desired) {
            toggleService.text = getString(R.string.engine_stop)
            styleButton(toggleService, primary = false, danger = true)
        } else {
            toggleService.text = getString(R.string.engine_start)
            styleButton(toggleService, primary = false, danger = false)
        }

        val health = EngineConfig.readHostHealth(this)
        metricBattery.text = if (health.batteryPercent != null) {
            "${health.batteryPercent}%${if (health.charging) " ⚡" else ""}"
        } else "--"
        metricTemp.text = if (health.tempC != null) {
            String.format(Locale.US, "%.1f°C", health.tempC)
        } else "--"
        metricStorage.text = health.freeStorage

        refreshAttentionCount()
    }

    private fun refreshAttentionCount() {
        if (!visible || checkingAttention) return
        checkingAttention = true
        checks.execute {
            val count = runCatching {
                FeatureStatus.collect(applicationContext, config).count { it.attention }
            }.getOrDefault(0)
            handler.post {
                checkingAttention = false
                if (!visible || isDestroyed) return@post
                if (count > 0) {
                    attentionSummary.text = getString(R.string.engine_attention_summary, count)
                    attentionSummary.visibility = View.VISIBLE
                } else {
                    attentionSummary.visibility = View.GONE
                }
            }
        }
    }

    private fun onToggleService() {
        if (EngineService.active || state.policy.desiredRunning) {
            AlertDialog.Builder(this)
                .setTitle(R.string.engine_stop_title)
                .setMessage(R.string.engine_stop_message)
                .setNegativeButton("取消", null)
                .setPositiveButton(R.string.engine_stop) { _, _ ->
                    state.update { it.manualStop() }
                    if (EngineService.active) {
                        startService(Intent(this, EngineService::class.java).setAction(EngineService.STOP))
                    } else {
                        state.recordStatus("本机服务已停止")
                    }
                    refreshLocalNode()
                }
                .show()
        } else {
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
    }

    private fun launchEngine() {
        try {
            startForegroundService(Intent(this, EngineService::class.java).setAction(EngineService.START))
            toggleService.isEnabled = false
            handler.postDelayed({
                if (!isDestroyed) {
                    toggleService.isEnabled = true
                    refreshLocalNode()
                }
            }, 600)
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
        }
    }

    private fun copyAccessUrl() {
        val urls = lastUrls.ifEmpty { config.accessUrls(this) }
        if (urls.isEmpty()) return
        if (urls.size == 1) {
            writeClipboard(urls.first())
        } else {
            AlertDialog.Builder(this)
                .setTitle(R.string.engine_choose_address)
                .setItems(urls.toTypedArray()) { _, index -> writeClipboard(urls[index]) }
                .setNegativeButton("取消", null)
                .show()
        }
    }

    private fun writeClipboard(url: String) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        cm.setPrimaryClip(ClipData.newPlainText("camera-hub url", url))
        Toast.makeText(this, getString(R.string.engine_copied, url), Toast.LENGTH_SHORT).show()
    }

    private fun openWebManagement() {
        if (!EngineService.active) {
            startActivity(Intent(this, EngineActivity::class.java))
            return
        }
        runCatching {
            startForegroundService(
                Intent(this, EngineService::class.java).setAction(EngineService.RESUME_VOICE),
            )
        }
        openBrowser(config.url)
    }
}
