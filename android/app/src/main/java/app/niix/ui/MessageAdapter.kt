package app.niix.ui

import android.content.Context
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

    var blurEnabled: Boolean = true
        set(value) {
            if (field == value) return
            field = value
            @Suppress("NotifyDataSetChanged")
            notifyDataSetChanged()
        }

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
        val index = items.indexOfFirst { it.id == m.id }
        if (index >= 0) notifyItemChanged(index)
    }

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
        val previous = highlightedId
        if (previous == messageId) return
        highlightedId = messageId
        for (id in listOfNotNull(previous, messageId)) {
            val position = items.indexOfFirst { it.id == id }
            if (position >= 0) notifyItemChanged(position)
        }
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
        val sender = m.senderName
        if (showSenders && !m.outgoing && m.notice == null && sender != null) {
            holder.sender?.visibility = View.VISIBLE
            holder.sender?.text = sender
        } else {
            holder.sender?.visibility = View.GONE
        }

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
            holder.body.setBlurred(hidden)
            if (hidden) {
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
        if (m.body.isNotBlank()) {
            holder.body.visibility = View.VISIBLE
            holder.body.text = m.body
            holder.body.setBlurred(hidden)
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
        val sender: TextView? = view.findViewById(R.id.sender)
        val quote: TextView = view.findViewById(R.id.quote)
        val body: TextView = view.findViewById(R.id.body)
        val time: TextView = view.findViewById(R.id.time)
        val attachmentImage: ImageView = view.findViewById(R.id.attachment_image)
        val attachmentChip: TextView = view.findViewById(R.id.attachment_chip)
    }

    // ---- Constants ----
    companion object {
        private const val TYPE_OUT = 1
        private const val TYPE_IN = 2
    }
}
