-- Hand application/dialog-info+xml to Wireshark's own XML dissector.
--
-- Wireshark routes some 192 "+xml" media types to the xml dissector and, as of 4.6.4, this is not one of
-- them: a dialog-info body is otherwise shown as undissected text. That matters, because asserting on
-- undissected text is asserting on our own bytes echoed back — a round trip, which is exactly what using
-- an independent decoder is meant to avoid. With this registered, Wireshark's XML parser reads the bytes
-- and builds a tree, and `xml.tag` / `xml.attribute` / `xml.cdata` are its reading of them rather than
-- ours.
--
-- `-d` cannot do this: the media_type table is not a "decode as" layer type ("Unknown layer type --
-- media_type"), so Lua is the way in. tshark needs `-X lua_script:<this file>`.
local media_type = DissectorTable.get("media_type")
media_type:add("application/dialog-info+xml", Dissector.get("xml"))
