package app.niix.ui

import android.content.Context
import android.graphics.BlurMaskFilter
import android.graphics.Color
import android.text.format.DateUtils
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.widget.ImageView
import android.widget.TextView
import androidx.recyclerview.widget.DiffUtil
import androidx.recyclerview.widget.RecyclerView
import app.niix.R
import uniffi.niix_ffi.FileInfo
import uniffi.niix_ffi.FileKind
import uniffi.niix_ffi.FileState
import uniffi.niix_ffi.MessageInfo
import uniffi.niix_ffi.MessageStatus

class MessageAdapter(
    private val onLongClick: (MessageInfo) -> Unit,
    private val bindImage: (ImageView, Long) -> Unit,
    private val onOpenAttachment: (MessageInfo, FileInfo) -> Unit,
) : RecyclerView.Adapter<MessageAdapter.VH>() {

    private val items = mutableListOf<MessageInfo>()
    private var highlightedId: Long? = null

    /** Whether blurring is on at all. Set by the activity. */
    var blurEnabled: Boolean = true
        set(value) {
            if (field == value) return
            field = value
            // Affects every row but no message, so the diff in submit() wouldn't redraw anything.
            @Suppress("NotifyDataSetChanged")
            notifyDataSetChanged()
        }

    /** True in group chats, where incoming messages say who wrote them. */
    var showSenders: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            @Suppress("NotifyDataSetChanged")
            notifyDataSetChanged()
        }

    private fun isHidden(m: MessageInfo): Boolean =
        blurEnabled && !m.outgoing && m.notice == null && !Revealed.contains(m.id)

    private fun reveal(m: MessageInfo) {
        if (Revealed.contains(m.id)) return
        Revealed.add(m.id)
        // Update just this row. Reloading the list would scroll to the bottom and lose the message
        // the user just tapped.
        val index = items.indexOfFirst { it.id == m.id }
        if (index >= 0) notifyItemChanged(index)
    }

    /**
     * BlurMaskFilter only works on a software layer. On a hardware layer it silently does nothing
     * and the text stays readable.
     */
    private fun applyTextBlur(view: TextView, hidden: Boolean) {
        if (hidden) {
            view.setLayerType(View.LAYER_TYPE_SOFTWARE, null)
            view.paint.maskFilter = BlurMaskFilter((view.textSize / 2.2f).coerceAtLeast(4f), BlurMaskFilter.Blur.NORMAL)
        } else {
            view.paint.maskFilter = null
            view.setLayerType(View.LAYER_TYPE_NONE, null)
        }
        view.invalidate()
    }

    /**
     * Replaces the list, redrawing only rows whose content changed. The chat reloads on every
     * change, and redrawing everything would decrypt and decode every visible image again.
     */
    fun submit(messages: List<MessageInfo>) {
        val old = items.toList()
        val diff = DiffUtil.calculateDiff(object : DiffUtil.Callback() {
            override fun getOldListSize() = old.size
            override fun getNewListSize() = messages.size
            override fun areItemsTheSame(o: Int, n: Int) = old[o].id == messages[n].id
            override fun areContentsTheSame(o: Int, n: Int) = old[o] == messages[n]
        })
        items.clear()
        items.addAll(messages)
        diff.dispatchUpdatesTo(this)
    }

    fun currentItems(): List<MessageInfo> = items

    fun setHighlighted(messageId: Long?) {
        if (highlightedId == messageId) return
        highlightedId = messageId
        @Suppress("NotifyDataSetChanged")
        notifyDataSetChanged()
    }

    override fun getItemViewType(position: Int): Int = if (items[position].outgoing) TYPE_OUT else TYPE_IN

    override fun onCreateViewHolder(parent: ViewGroup, viewType: Int): VH {
        val layout = if (viewType == TYPE_OUT) R.layout.item_message_out else R.layout.item_message_in
        return VH(LayoutInflater.from(parent.context).inflate(layout, parent, false))
    }

    override fun getItemCount(): Int = items.size

    override fun onBindViewHolder(holder: VH, position: Int) {
        val m = items[position]
        val context = holder.itemView.context
        // Date as well as time, otherwise yesterday evening looks later than this morning. Android
        // leaves out the year for the current year.
        val time = DateUtils.formatDateTime(
            context,
            m.sentAt,
            DateUtils.FORMAT_SHOW_TIME or DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_ABBREV_ALL,
        )
        when {
            m.outgoing && m.status == MessageStatus.FAILED -> {
                holder.time.text = "$time · ${context.getString(R.string.delivery_failed)}"
                holder.time.setTextColor(context.themeColor(R.attr.niixDanger))
            }
            m.outgoing && m.status == MessageStatus.RELAYED -> {
                holder.time.text = "$time · ${context.getString(R.string.delivery_relayed)}"
                holder.time.setTextColor(context.themeColor(R.attr.niixOnSurfaceMuted))
            }
            else -> {
                holder.time.text = time
                holder.time.setTextColor(context.themeColor(R.attr.niixOnSurfaceMuted))
            }
        }
        holder.itemView.setOnLongClickListener { if (m.notice == null) onLongClick(m); true }
        // Sender name in groups only. In a direct chat it's just noise.
        val sender = m.senderName
        if (showSenders && !m.outgoing && m.notice == null && sender != null) {
            holder.sender?.visibility = View.VISIBLE
            holder.sender?.text = sender
        } else {
            holder.sender?.visibility = View.GONE
        }

        // The quote shows what the original says on this device now, and says so if it's gone.
        val reply = m.reply
        if (reply == null) {
            holder.quote.visibility = View.GONE
        } else {
            holder.quote.visibility = View.VISIBLE
            holder.quote.text = when {
                reply.id == null -> context.getString(R.string.reply_original_unavailable)
                reply.body.isEmpty() -> context.getString(R.string.attachment_label)
                else -> reply.body
            }
        }

        holder.itemView.setBackgroundColor(
            if (m.id == highlightedId) context.themeColor(R.attr.niixSearchHighlight) else Color.TRANSPARENT,
        )

        val notice = m.notice
        val file = m.file
        if (notice != null || file == null) {
            holder.body.visibility = View.VISIBLE
            holder.attachmentImage.visibility = View.GONE
            holder.attachmentChip.visibility = View.GONE
            holder.body.text = if (notice != null) noticeText(notice, if (m.outgoing) null else m.senderName) else m.body
            val hidden = isHidden(m)
            applyTextBlur(holder.body, hidden)
            if (hidden) {
                // Tapping anywhere on the row reveals it, since a blurred message gives no clue
                // where the words are.
                holder.itemView.setOnClickListener { reveal(m) }
            } else {
                holder.itemView.setOnClickListener(null)
                holder.itemView.isClickable = false
            }
            return
        }

        holder.itemView.setOnClickListener(null)
        holder.itemView.isClickable = false
        val hidden = isHidden(m)
        // The caption, if the file came with one.
        if (m.body.isNotBlank()) {
            holder.body.visibility = View.VISIBLE
            holder.body.text = m.body
            applyTextBlur(holder.body, hidden)
        } else {
            holder.body.visibility = View.GONE
        }

        val isImage = file.kind == FileKind.IMAGE || file.mime.startsWith("image/")
        if (isImage && file.state == FileState.HERE && !hidden) {
            holder.attachmentChip.visibility = View.GONE
            holder.attachmentImage.visibility = View.VISIBLE
            holder.attachmentImage.setImageDrawable(null)
            holder.attachmentImage.tag = m.id
            bindImage(holder.attachmentImage, m.id)
            holder.attachmentImage.setOnClickListener { onOpenAttachment(m, file) }
            return
        }
        // Images aren't blurred in place, because a blurred photo can still give away what it
        // shows. A chip stands in until it's revealed.
        holder.attachmentImage.visibility = View.GONE
        holder.attachmentChip.visibility = View.VISIBLE
        holder.attachmentChip.text = if (hidden) context.getString(R.string.message_tap_to_reveal) else chipLabel(context, file)
        holder.attachmentChip.setOnClickListener {
            when {
                hidden -> reveal(m)
                file.state == FileState.HERE -> onOpenAttachment(m, file)
            }
        }
    }

    private fun chipLabel(context: Context, file: FileInfo): String {
        // A retired attachment says it's gone instead of failing every time it's tapped.
        if (file.state == FileState.UNAVAILABLE) {
            return "🚫 " + context.getString(R.string.attachment_unavailable)
        }
        if (file.state == FileState.TRANSFERRING) {
            return "⏳ " + context.getString(R.string.attachment_download_failed)
        }
        val kind = when {
            file.kind == FileKind.VOICE || file.mime.startsWith("audio/") -> R.string.attachment_kind_audio
            file.mime.startsWith("video/") -> R.string.attachment_kind_video
            else -> R.string.attachment_kind_file
        }
        val length = if (file.durationMs > 0u) " ${clock(file.durationMs.toLong())}" else ""
        return "📎 ${context.getString(kind)}$length • " + context.getString(R.string.attachment_tap_open)
    }

    class VH(view: View) : RecyclerView.ViewHolder(view) {
        // Incoming layout only; outgoing messages never need a sender line.
        val sender: TextView? = view.findViewById(R.id.sender)
        val quote: TextView = view.findViewById(R.id.quote)
        val body: TextView = view.findViewById(R.id.body)
        val time: TextView = view.findViewById(R.id.time)
        val attachmentImage: ImageView = view.findViewById(R.id.attachment_image)
        val attachmentChip: TextView = view.findViewById(R.id.attachment_chip)
    }

    companion object {
        private const val TYPE_OUT = 1
        private const val TYPE_IN = 2
    }
}
