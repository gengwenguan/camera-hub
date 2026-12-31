package site.gwghome.camerahub

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.graphics.drawable.StateListDrawable
import android.text.InputType
import android.text.method.HideReturnsTransformationMethod
import android.text.method.PasswordTransformationMethod
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

/** Small shared style helpers for platform Views; no UI framework dependency. */
class NativeUi(val context: Context) {
    fun dp(value: Int) = (value * context.resources.displayMetrics.density).toInt()
    fun color(id: Int) = context.getColor(id)

    fun column(padding: Int = 0) = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(padding), dp(padding), dp(padding), dp(padding))
    }

    fun row() = LinearLayout(context).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
    }

    fun scroll(content: View) = ScrollView(context).apply {
        isFillViewport = true
        clipToPadding = false
        setBackgroundColor(color(R.color.canvas))
        addView(content)
    }

    fun shape(fill: Int, radius: Int = 12, stroke: Int = R.color.divider) = GradientDrawable().apply {
        setColor(color(fill))
        cornerRadius = dp(radius).toFloat()
        setStroke(dp(1), color(stroke))
    }

    fun card(
        parent: LinearLayout,
        fill: Int = R.color.surface,
        stroke: Int = R.color.divider,
    ): LinearLayout = column(16).also {
        it.background = shape(fill, 14, stroke)
        parent.addView(it, LinearLayout.LayoutParams(-1, -2).apply { bottomMargin = dp(12) })
    }

    fun text(
        parent: LinearLayout,
        value: String,
        size: Float = 14f,
        muted: Boolean = false,
        bold: Boolean = false,
    ): TextView = TextView(context).also {
        it.text = value
        it.textSize = size
        it.setTextColor(color(if (muted) R.color.muted else R.color.ink))
        it.setLineSpacing(dp(2).toFloat(), 1f)
        it.setPadding(0, dp(2), 0, dp(3))
        if (bold || size >= 16f) {
            it.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        }
        parent.addView(it, LinearLayout.LayoutParams(-1, -2))
    }

    fun pill(value: String, fgColor: Int, bgColor: Int): TextView = TextView(context).apply {
        text = value
        textSize = 12f
        typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        setTextColor(color(fgColor))
        gravity = Gravity.CENTER
        setPadding(dp(10), dp(4), dp(10), dp(4))
        background = shape(bgColor, 99, bgColor)
    }

    fun buttonBackground(primary: Boolean = false, danger: Boolean = false): RippleDrawable {
        val enabledFill = when {
            primary -> R.color.accent
            danger -> R.color.soft_danger
            else -> R.color.soft_accent
        }
        val enabledStroke = when {
            primary -> R.color.accent
            danger -> R.color.danger
            else -> R.color.divider
        }
        val states = StateListDrawable().apply {
            addState(
                intArrayOf(-android.R.attr.state_enabled),
                shape(R.color.surface_alt, 10, R.color.divider),
            )
            addState(intArrayOf(), shape(enabledFill, 10, enabledStroke))
        }
        return RippleDrawable(ColorStateList.valueOf(color(R.color.divider)), states, null)
    }

    fun buttonTextColor(primary: Boolean = false, danger: Boolean = false): ColorStateList {
        val enabledColor = when {
            primary -> R.color.on_accent
            danger -> R.color.danger
            else -> R.color.accent
        }
        return ColorStateList(
            arrayOf(intArrayOf(-android.R.attr.state_enabled), intArrayOf()),
            intArrayOf(color(R.color.muted), color(enabledColor)),
        )
    }

    fun button(
        parent: LinearLayout,
        value: String,
        primary: Boolean = false,
        danger: Boolean = false,
        action: () -> Unit,
    ): Button = Button(context).also {
        it.text = value
        it.textSize = 14f
        it.isAllCaps = false
        it.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        it.minHeight = dp(46)
        it.minimumHeight = dp(46)
        it.stateListAnimator = null
        it.setTextColor(buttonTextColor(primary, danger))
        it.background = buttonBackground(primary, danger)
        it.setOnClickListener { action() }
        parent.addView(it, LinearLayout.LayoutParams(-1, -2).apply { topMargin = dp(8) })
    }

    fun compactButton(
        value: String,
        primary: Boolean = false,
        danger: Boolean = false,
        action: () -> Unit,
    ): Button = Button(context).apply {
        text = value
        textSize = 13f
        isAllCaps = false
        typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        minWidth = 0
        minimumWidth = 0
        minHeight = dp(38)
        minimumHeight = dp(38)
        setPadding(dp(14), dp(6), dp(14), dp(6))
        stateListAnimator = null
        setTextColor(buttonTextColor(primary, danger))
        background = buttonBackground(primary, danger)
        setOnClickListener { action() }
    }

    fun topBar(
        parent: LinearLayout,
        title: String,
        onBack: () -> Unit,
        trailingLabel: String? = null,
        onTrailing: (() -> Unit)? = null,
    ): LinearLayout = row().also { bar ->
        val back = Button(context).apply {
            text = "←"
            textSize = 18f
            isAllCaps = false
            contentDescription = "返回"
            minWidth = 0
            minimumWidth = 0
            minHeight = dp(44)
            minimumHeight = dp(44)
            setPadding(0, 0, 0, 0)
            stateListAnimator = null
            setTextColor(color(R.color.ink))
            background = RippleDrawable(
                ColorStateList.valueOf(color(R.color.divider)),
                shape(R.color.surface, 12, R.color.divider),
                null,
            )
            setOnClickListener { onBack() }
        }
        bar.addView(back, LinearLayout.LayoutParams(dp(44), dp(44)))
        val heading = TextView(context).apply {
            text = title
            textSize = 19f
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setTextColor(color(R.color.ink))
            setPadding(dp(12), 0, dp(8), 0)
        }
        bar.addView(heading, LinearLayout.LayoutParams(0, -2, 1f))
        if (trailingLabel != null && onTrailing != null) {
            bar.addView(
                compactButton(trailingLabel, action = onTrailing),
                LinearLayout.LayoutParams(-2, -2),
            )
        }
        parent.addView(bar, LinearLayout.LayoutParams(-1, -2).apply { bottomMargin = dp(12) })
    }

    fun field(
        parent: LinearLayout,
        label: String,
        value: String = "",
        type: Int = InputType.TYPE_CLASS_TEXT,
        secret: Boolean = false,
    ): EditText {
        val heading = text(parent, label, 13f, true)
        val input = EditText(context).apply {
            id = View.generateViewId()
            heading.labelFor = id
            isSingleLine = true
            inputType = if (secret) {
                InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            } else {
                type
            }
            if (secret) transformationMethod = PasswordTransformationMethod.getInstance()
            textSize = 15f
            minHeight = dp(44)
            setPadding(dp(12), dp(8), dp(12), dp(8))
            background = shape(R.color.canvas, 10, R.color.divider)
            setTextColor(color(R.color.ink))
            setHintTextColor(color(R.color.muted))
            setText(value)
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
            isSaveEnabled = !secret
        }
        if (secret) {
            val container = row()
            container.addView(input, LinearLayout.LayoutParams(0, -2, 1f))
            var visible = false
            lateinit var toggle: Button
            toggle = compactButton("显示") {
                visible = !visible
                val pos = input.selectionStart.coerceAtLeast(0)
                input.transformationMethod = if (visible) {
                    HideReturnsTransformationMethod.getInstance()
                } else {
                    PasswordTransformationMethod.getInstance()
                }
                toggle.text = if (visible) "隐藏" else "显示"
                input.setSelection(minOf(pos, input.text.length))
            }
            container.addView(toggle, LinearLayout.LayoutParams(-2, -2).apply {
                marginStart = dp(8)
            })
            parent.addView(container, LinearLayout.LayoutParams(-1, -2).apply {
                topMargin = dp(2)
                bottomMargin = dp(8)
            })
        } else {
            parent.addView(input, LinearLayout.LayoutParams(-1, -2).apply {
                topMargin = dp(2)
                bottomMargin = dp(8)
            })
        }
        return input
    }
}
