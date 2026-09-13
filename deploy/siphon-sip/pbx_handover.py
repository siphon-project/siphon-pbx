# Temporary. siphon-sip 1.8.7 does not start without a routing script, and a script is the only way a
# call reaches its control plane in that release. This one hands every new call to siphon-pbx and
# does nothing else: REGISTER and every other request get siphon-sip's own answers. It goes as soon as
# siphon-sip hands calls to a control application from configuration alone.
from siphon import b2bua


@b2bua.on_invite
def hand_over(call):
    call.handover("pbx")
