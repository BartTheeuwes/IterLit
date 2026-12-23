Attribute VB_Name = "IterLitCite"
Option Explicit

' =============================================================================
' IterLit Global Word Plugin (IterLit.dotm)
' Persistent cross-document citation & bibliography integration for Microsoft
' Word on Windows and macOS (personal and work/university Microsoft 365 accounts).
'
' 100% document-compatible with IterLit Cite / LitReader Cite (.docx):
'   - Citation ContentControls tagged `lr_c_<cluster_id>`
'   - Bibliography ContentControl tagged `lr_bib`
'   - Document metadata stored in CustomXMLPart namespace `urn:litreader:cite:v1`
'     (`<litreader xmlns="urn:litreader:cite:v1">BASE64</litreader>`)
'     with automatic fallback to CustomDocumentProperty `LitReaderCiteMeta`.
' =============================================================================

Private Const BRIDGE_URL As String = "http://127.0.0.1:8000"
Private Const XML_NAMESPACE As String = "urn:litreader:cite:v1"
Private Const CITE_TAG_PREFIX As String = "lr_c_"
Private Const BIB_TAG As String = "lr_bib"
Private Const CUSTOM_PROP_KEY As String = "LitReaderCiteMeta"

' Numeric Word constants so code compiles identically on Windows & Mac Word
Private Const WD_CC_RICH_TEXT As Long = 0
Private Const WD_CC_BOUNDING_BOX As Long = 0
Private Const WD_STYLE_NORMAL As Long = -1
Private Const WD_COLLAPSE_END As Long = 0
Private Const WD_STORY_MAIN As Long = 1

Private gBusy As Boolean

' ==================== Ribbon Callbacks (ByVal control As Object) ====================

Public Sub IterLit_ToggleSidebar(ByVal control As Object)
    Dim reqBody As String
    reqBody = BuildDocPayload("sidebar", False)
    Dim resp As String
    resp = HttpPostAscii(BRIDGE_URL & "/api/word/vba/sidebar", reqBody)
    If Len(resp) = 0 Then
        MsgBox "Could not connect to the IterLit desktop app (127.0.0.1:8000)." & vbCrLf & vbCrLf & _
               "Please open IterLit and click IterLit Sidebar again.", _
               vbInformation, "IterLit"
    End If
End Sub

Public Sub IterLit_AddEditCitation(ByVal control As Object)
    RunIterLitAction "cite"
End Sub

Public Sub IterLit_InsertBibliography(ByVal control As Object)
    RunIterLitAction "bib"
End Sub

Public Sub IterLit_RefreshDocument(ByVal control As Object)
    RunIterLitAction "refresh"
End Sub

Public Sub IterLit_ChangeStyle(ByVal control As Object)
    RunIterLitAction "style"
End Sub

Public Sub IterLit_OpenApp(ByVal control As Object)
    Dim resp As String
    resp = HttpPostAscii(BRIDGE_URL & "/api/app/focus", "{}")
    If Len(resp) = 0 Then
        MsgBox "IterLit does not appear to be running." & vbCrLf & vbCrLf & _
               "Please open the IterLit desktop app and try again.", _
               vbInformation, "IterLit"
    End If
End Sub

' Called directly by the docked IterLit Cite sidebar to execute an insert, edit,
' style change, bibliography update, refresh, or live cursor sync in the active document.
Public Sub IterLit_ApplyPending()
    If gBusy Then Exit Sub
    If Documents.Count = 0 Then Exit Sub

    Dim doc As Document
    Set doc = ActiveDocument
    Dim reqBody As String
    reqBody = BuildDocPayload("execute", False)

    gBusy = True
    On Error GoTo PendingErr

    Dim resp As String
    resp = HttpPostAscii(BRIDGE_URL & "/api/word/vba/execute-op", reqBody)
    If Len(resp) = 0 Then
        gBusy = False
        Exit Sub
    End If

    Dim statusVal As String
    statusVal = GetHeaderValue(resp, "STATUS")
    If statusVal = "OK" Then
        ApplyVbaResponse doc, resp
        MaybeRenumberAfterInsert doc, resp
        Dim okMsg As String
        okMsg = UnescapeText(GetHeaderValue(resp, "MSG"))
        If Len(okMsg) > 0 Then
            Application.StatusBar = "IterLit: " & okMsg
        End If
    End If

    gBusy = False
    Exit Sub

PendingErr:
    gBusy = False
End Sub

Private Function BuildDocPayload(ByVal actionName As String, ByRef outInBib As Boolean) As String
    outInBib = False
    Dim docName As String
    Dim activeCluster As String
    Dim orderCsv As String
    Dim hasBib As Boolean
    Dim metaB64 As String
    Dim metaJson As String

    docName = ""
    activeCluster = ""
    orderCsv = ""
    hasBib = False
    metaB64 = ""
    metaJson = ""

    If Documents.Count > 0 Then
        Dim doc As Document
        Set doc = ActiveDocument
        On Error Resume Next
        docName = CStr(doc.Name)
        On Error GoTo 0
        activeCluster = DetectActiveCluster(outInBib)
        CollectDocumentOrder doc, orderCsv, hasBib
        ReadDocMeta doc, metaB64, metaJson
    End If

    Dim reqBody As String
    reqBody = "ACTION=" & actionName & vbLf & _
              "DOC_NAME=" & EscapeField(docName) & vbLf & _
              "ACTIVE_CLUSTER=" & activeCluster & vbLf & _
              "ORDER=" & orderCsv & vbLf & _
              "HAS_BIB=" & IIf(hasBib, "1", "0") & vbLf
    If Len(metaB64) > 0 Then
        reqBody = reqBody & "META_B64=" & metaB64 & vbLf
    ElseIf Len(metaJson) > 0 Then
        reqBody = reqBody & "META_JSON=" & EscapeField(metaJson) & vbLf
    End If
    BuildDocPayload = reqBody
End Function

Private Sub MaybeRenumberAfterInsert(ByVal doc As Document, ByVal resp As String)
    If GetHeaderValue(resp, "RENUMBER") <> "1" Then Exit Sub
    Dim newOrder As String
    Dim newHasBib As Boolean
    CollectDocumentOrder doc, newOrder, newHasBib
    Dim newMetaB64 As String
    newMetaB64 = GetHeaderValue(resp, "META_B64")
    Dim docName As String
    On Error Resume Next
    docName = CStr(doc.Name)
    On Error GoTo 0
    Dim refBody As String
    refBody = "ACTION=refresh" & vbLf & _
              "DOC_NAME=" & EscapeField(docName) & vbLf & _
              "ACTIVE_CLUSTER=" & vbLf & _
              "ORDER=" & newOrder & vbLf & _
              "HAS_BIB=" & IIf(newHasBib, "1", "0") & vbLf & _
              "META_B64=" & newMetaB64 & vbLf
    Dim refResp As String
    refResp = HttpPostAscii(BRIDGE_URL & "/api/word/vba/start", refBody)
    If GetHeaderValue(refResp, "STATUS") = "OK" Then
        ApplyVbaResponse doc, refResp
    End If
End Sub

' ==================== Main Action Orchestrator ====================

Private Sub RunIterLitAction(ByVal actionName As String)
    If gBusy Then
        MsgBox "IterLit is waiting for your previous selection in the IterLit window.", _
               vbInformation, "IterLit"
        Exit Sub
    End If

    If Documents.Count = 0 Then
        MsgBox "Please open a Word document before using IterLit.", vbInformation, "IterLit"
        Exit Sub
    End If

    Dim doc As Document
    Set doc = ActiveDocument

    Dim inBib As Boolean
    Dim reqBody As String
    reqBody = BuildDocPayload(actionName, inBib)

    If actionName = "cite" And inBib Then
        MsgBox "Your cursor is inside the IterLit Bibliography block." & vbCrLf & _
               "Click somewhere in the manuscript text to insert a citation.", _
               vbInformation, "IterLit"
        Exit Sub
    End If

    gBusy = True
    On Error GoTo CleanupErr

    Application.StatusBar = "IterLit: connecting..."
    Dim resp As String
    resp = HttpPostAscii(BRIDGE_URL & "/api/word/vba/start", reqBody)
    If Len(resp) = 0 Then
        Application.StatusBar = False
        gBusy = False
        MsgBox "Could not connect to the IterLit desktop app (127.0.0.1:8000)." & vbCrLf & vbCrLf & _
               "Please open IterLit and click the button again.", _
               vbExclamation, "IterLit"
        Exit Sub
    End If

    Dim statusVal As String
    statusVal = GetHeaderValue(resp, "STATUS")

    ' If user interaction is open in IterLit (Quick Cite Picker / Style Picker),
    ' long-poll cleanly with DoEvents so Word stays responsive and never freezes.
    If statusVal = "PENDING" Then
        Dim sessionId As String
        sessionId = GetHeaderValue(resp, "SESSION")
        Application.StatusBar = "IterLit: choose papers or style in the IterLit window..."

        Dim pollCount As Long
        pollCount = 0
        Do While statusVal = "PENDING" And pollCount < 2400
            DoEvents
            resp = HttpGetAscii(BRIDGE_URL & "/api/word/vba/poll?id=" & sessionId & "&wait_ms=250")
            If Len(resp) = 0 Then
                statusVal = "ERROR"
                Exit Do
            End If
            statusVal = GetHeaderValue(resp, "STATUS")
            pollCount = pollCount + 1
        Loop
    End If

    If statusVal = "CANCEL" Then
        Application.StatusBar = "IterLit: cancelled."
        On Error Resume Next
        Application.Activate
        On Error GoTo 0
        gBusy = False
        Exit Sub
    End If

    If statusVal <> "OK" Then
        Dim errMsg As String
        errMsg = UnescapeText(GetHeaderValue(resp, "MSG"))
        If Len(errMsg) = 0 Then errMsg = "IterLit returned an unexpected response (" & statusVal & ")."
        Application.StatusBar = False
        gBusy = False
        MsgBox errMsg, vbExclamation, "IterLit"
        Exit Sub
    End If

    ' Apply all citation insertions, updates, bibliography updates, and metadata atomically
    ApplyVbaResponse doc, resp

    ' If a new citation was inserted into a document that already had citations,
    ' run one instant silent refresh so numeric styles re-number in exact document order.
    MaybeRenumberAfterInsert doc, resp

    Dim okMsg As String
    okMsg = UnescapeText(GetHeaderValue(resp, "MSG"))
    If Len(okMsg) > 0 Then
        Application.StatusBar = "IterLit: " & okMsg
    Else
        Application.StatusBar = "IterLit: citations updated."
    End If

    On Error Resume Next
    Application.Activate
    On Error GoTo 0
    gBusy = False
    Exit Sub

CleanupErr:
    Dim errText As String
    errText = Err.Description
    Application.StatusBar = False
    gBusy = False
    MsgBox "IterLit encountered an error updating Word: " & errText, vbExclamation, "IterLit"
End Sub

' ==================== Document Inspection & Metadata ====================

Private Function DetectActiveCluster(ByRef isInBib As Boolean) As String
    isInBib = False
    DetectActiveCluster = ""
    On Error Resume Next

    Dim cc As ContentControl
    Set cc = Selection.Range.ParentContentControl
    If cc Is Nothing Then
        If Selection.Range.ContentControls.Count > 0 Then
            Set cc = Selection.Range.ContentControls(1)
        End If
    End If

    If Not cc Is Nothing Then
        Dim tagStr As String
        tagStr = CStr(cc.Tag)
        If tagStr = BIB_TAG Then
            isInBib = True
        ElseIf Left$(tagStr, Len(CITE_TAG_PREFIX)) = CITE_TAG_PREFIX Then
            DetectActiveCluster = Mid$(tagStr, Len(CITE_TAG_PREFIX) + 1)
        End If
    End If
    On Error GoTo 0
End Function

Private Sub CollectDocumentOrder(ByVal doc As Document, ByRef orderCsv As String, ByRef hasBib As Boolean)
    orderCsv = ""
    hasBib = False
    Dim seen As String
    seen = ","

    Dim sr As Range
    Dim cur As Range
    Dim cc As ContentControl
    Dim tagStr As String
    Dim cid As String

    On Error Resume Next
    For Each sr In doc.StoryRanges
        Set cur = sr
        Do While Not cur Is Nothing
            For Each cc In cur.ContentControls
                tagStr = CStr(cc.Tag)
                If tagStr = BIB_TAG Then
                    hasBib = True
                ElseIf Left$(tagStr, Len(CITE_TAG_PREFIX)) = CITE_TAG_PREFIX Then
                    cid = Mid$(tagStr, Len(CITE_TAG_PREFIX) + 1)
                    If Len(cid) > 0 And InStr(1, seen, "," & cid & ",", vbBinaryCompare) = 0 Then
                        seen = seen & cid & ","
                        If Len(orderCsv) > 0 Then
                            orderCsv = orderCsv & "," & cid
                        Else
                            orderCsv = cid
                        End If
                    End If
                End If
            Next cc
            Set cur = cur.NextStoryRange
        Loop
    Next sr
    On Error GoTo 0
End Sub

Private Sub ReadDocMeta(ByVal doc As Document, ByRef metaB64 As String, ByRef metaJson As String)
    metaB64 = ""
    metaJson = ""

    ' 1. Preferred: Word CustomXMLPart (urn:litreader:cite:v1) via late-bound Object
    On Error Resume Next
    Dim docObj As Object
    Set docObj = doc
    Dim parts As Object
    Set parts = docObj.CustomXMLParts.SelectByNamespace(XML_NAMESPACE)
    If Not parts Is Nothing Then
        If parts.Count > 0 Then
            Dim xmlText As String
            xmlText = CStr(parts(parts.Count).XML)
            Dim pOpen As Long
            Dim pClose As Long
            pOpen = InStr(1, xmlText, ">", vbBinaryCompare)
            pClose = InStrRev(xmlText, "</", -1, vbBinaryCompare)
            If pOpen > 0 And pClose > pOpen Then
                metaB64 = Trim$(Mid$(xmlText, pOpen + 1, pClose - pOpen - 1))
                metaB64 = Replace(metaB64, vbCr, "")
                metaB64 = Replace(metaB64, vbLf, "")
                metaB64 = Replace(metaB64, " ", "")
            End If
        End If
    End If

    ' 2. Fallback: CustomDocumentProperty LitReaderCiteMeta
    If Len(metaB64) = 0 Then
        Dim prop As Object
        Set prop = docObj.CustomDocumentProperties(CUSTOM_PROP_KEY)
        If Not prop Is Nothing Then
            metaJson = CStr(prop.Value)
        End If
    End If
    On Error GoTo 0
End Sub

Private Sub WriteDocMeta(ByVal doc As Document, ByVal metaB64 As String)
    If Len(metaB64) = 0 Then Exit Sub

    On Error Resume Next
    Dim docObj As Object
    Set docObj = doc
    Dim parts As Object
    Set parts = docObj.CustomXMLParts.SelectByNamespace(XML_NAMESPACE)
    If Not parts Is Nothing Then
        Dim i As Long
        For i = parts.Count To 1 Step -1
            parts(i).Delete
        Next i
    End If
    docObj.CustomXMLParts.Add "<litreader xmlns=""" & XML_NAMESPACE & """>" & metaB64 & "</litreader>"
    On Error GoTo 0
End Sub

' ==================== Applying Formatted Citations & Bibliography ====================

Private Sub ApplyVbaResponse(ByVal doc As Document, ByVal resp As String)
    Dim appObj As Object
    Set appObj = Application
    Dim undoStarted As Boolean
    On Error Resume Next
    appObj.UndoRecord.StartCustomRecord "IterLit Citation"
    undoStarted = (Err.Number = 0)
    Err.Clear
    On Error GoTo 0

    Dim prevScreenUpdating As Boolean
    prevScreenUpdating = Application.ScreenUpdating
    Application.ScreenUpdating = False

    On Error GoTo RestoreScreen

    Dim metaB64 As String
    Dim insertCid As String
    Dim deleteCid As String
    Dim ensureBib As Boolean

    metaB64 = GetHeaderValue(resp, "META_B64")
    insertCid = GetHeaderValue(resp, "INSERT_CLUSTER")
    deleteCid = GetHeaderValue(resp, "DELETE_CLUSTER")
    ensureBib = (GetHeaderValue(resp, "ENSURE_BIB") = "1")

    ' Parse clusters (CL=...) and bibliography entries (B=...)
    Dim lines() As String
    lines = Split(Replace(resp, vbCrLf, vbLf), vbLf)

    Dim clIds() As String
    Dim clRunFlags() As String
    Dim clRunTexts() As String
    Dim clCount As Long
    clCount = 0

    Dim bibRunFlags() As String
    Dim bibRunTexts() As String
    Dim bibEntryCount As Long
    bibEntryCount = 0

    Dim mode As String
    mode = ""
    Dim i As Long
    Dim ln As String
    Dim tabPos As Long
    Dim rFlag As String
    Dim rTxt As String

    For i = LBound(lines) To UBound(lines)
        ln = lines(i)
        If ln = "END" Then
            Exit For
        ElseIf Left$(ln, 3) = "CL=" Then
            mode = "CL"
            clCount = clCount + 1
            ReDim Preserve clIds(1 To clCount)
            ReDim Preserve clRunFlags(1 To clCount)
            ReDim Preserve clRunTexts(1 To clCount)
            clIds(clCount) = Mid$(ln, 4)
            clRunFlags(clCount) = ""
            clRunTexts(clCount) = ""
        ElseIf Left$(ln, 2) = "B=" Then
            mode = "BIB"
            bibEntryCount = bibEntryCount + 1
            ReDim Preserve bibRunFlags(1 To bibEntryCount)
            ReDim Preserve bibRunTexts(1 To bibEntryCount)
            bibRunFlags(bibEntryCount) = ""
            bibRunTexts(bibEntryCount) = ""
        ElseIf Left$(ln, 2) = "R=" Then
            tabPos = InStr(3, ln, vbTab, vbBinaryCompare)
            If tabPos > 3 Then
                rFlag = Mid$(ln, 3, tabPos - 3)
                rTxt = UnescapeText(Mid$(ln, tabPos + 1))
                If mode = "CL" And clCount > 0 Then
                    If Len(clRunFlags(clCount)) > 0 Then
                        clRunFlags(clCount) = clRunFlags(clCount) & ChrW$(30) & rFlag
                        clRunTexts(clCount) = clRunTexts(clCount) & ChrW$(30) & rTxt
                    Else
                        clRunFlags(clCount) = rFlag
                        clRunTexts(clCount) = rTxt
                    End If
                ElseIf mode = "BIB" And bibEntryCount > 0 Then
                    If Len(bibRunFlags(bibEntryCount)) > 0 Then
                        bibRunFlags(bibEntryCount) = bibRunFlags(bibEntryCount) & ChrW$(30) & rFlag
                        bibRunTexts(bibEntryCount) = bibRunTexts(bibEntryCount) & ChrW$(30) & rTxt
                    Else
                        bibRunFlags(bibEntryCount) = rFlag
                        bibRunTexts(bibEntryCount) = rTxt
                    End If
                End If
            End If
        End If
    Next i

    ' 1. Delete cleared cluster if requested
    If Len(deleteCid) > 0 Then
        DeleteControlsByTag doc, CITE_TAG_PREFIX & deleteCid
    End If

    ' 2. Insert a brand-new citation ContentControl at the current cursor if requested
    Dim newlyInsertedCC As ContentControl
    Set newlyInsertedCC = Nothing
    If Len(insertCid) > 0 Then
        Dim insRng As Range
        Set insRng = Selection.Range
        If insRng.End > insRng.Start Then
            insRng.Collapse WD_COLLAPSE_END
        End If
        Set newlyInsertedCC = doc.ContentControls.Add(WD_CC_RICH_TEXT, insRng)
        newlyInsertedCC.Tag = CITE_TAG_PREFIX & insertCid
        newlyInsertedCC.Title = "IterLit Citation"
        On Error Resume Next
        Dim ccObj As Object
        Set ccObj = newlyInsertedCC
        ccObj.Appearance = WD_CC_BOUNDING_BOX
        On Error GoTo RestoreScreen
    End If

    ' 3. Format EVERY citation ContentControl in the document (across all StoryRanges)
    Dim sr As Range
    Dim cur As Range
    Dim cc As ContentControl
    Dim bibCC As ContentControl
    Set bibCC = Nothing
    Dim tagStr As String
    Dim cid As String
    Dim clIdx As Long

    For Each sr In doc.StoryRanges
        Set cur = sr
        Do While Not cur Is Nothing
            For Each cc In cur.ContentControls
                tagStr = CStr(cc.Tag)
                If tagStr = BIB_TAG Then
                    Set bibCC = cc
                ElseIf Left$(tagStr, Len(CITE_TAG_PREFIX)) = CITE_TAG_PREFIX Then
                    cid = Mid$(tagStr, Len(CITE_TAG_PREFIX) + 1)
                    clIdx = FindClusterIndex(clIds, clCount, cid)
                    If clIdx > 0 Then
                        WriteRunsToContentControl doc, cc, clRunFlags(clIdx), clRunTexts(clIdx)
                    End If
                End If
            Next cc
            Set cur = cur.NextStoryRange
        Loop
    Next sr

    ' 4. Create bibliography block if requested and not present yet
    If ensureBib And bibCC Is Nothing Then
        Dim bRng As Range
        Set bRng = Selection.Range
        If bRng.End > bRng.Start Then bRng.Collapse WD_COLLAPSE_END
        bRng.InsertParagraphAfter
        bRng.Collapse WD_COLLAPSE_END
        bRng.Text = "References"
        On Error Resume Next
        bRng.Font.Bold = True
        bRng.Font.Size = 13
        On Error GoTo RestoreScreen
        bRng.InsertParagraphAfter
        bRng.Collapse WD_COLLAPSE_END
        On Error Resume Next
        bRng.Style = doc.Styles(WD_STYLE_NORMAL)
        bRng.Font.Bold = False
        On Error GoTo RestoreScreen
        Set bibCC = doc.ContentControls.Add(WD_CC_RICH_TEXT, bRng)
        bibCC.Tag = BIB_TAG
        bibCC.Title = "IterLit Bibliography"
        On Error Resume Next
        Dim bibObj As Object
        Set bibObj = bibCC
        bibObj.Appearance = WD_CC_BOUNDING_BOX
        On Error GoTo RestoreScreen
    End If

    ' 5. Update bibliography block if present
    If Not bibCC Is Nothing Then
        WriteBibliographyToControl doc, bibCC, bibRunFlags, bibRunTexts, bibEntryCount
    End If

    ' 6. Persist updated CustomXML metadata inside .docx
    WriteDocMeta doc, metaB64

    ' 7. Place cursor cleanly right AFTER any newly inserted citation and reset font
    If Not newlyInsertedCC Is Nothing Then
        On Error Resume Next
        newlyInsertedCC.Range.Select
        Selection.Collapse WD_COLLAPSE_END
        ' Step 1 character right so cursor exits the ContentControl in any story (body, table, footnote)
        Selection.MoveRight Unit:=1, Count:=1
        Selection.Font.Superscript = False
        Selection.Font.Subscript = False
        Selection.Font.Italic = False
        Selection.Font.Bold = False
        On Error GoTo RestoreScreen
    End If

RestoreScreen:
    Application.ScreenUpdating = prevScreenUpdating
    If undoStarted Then
        On Error Resume Next
        appObj.UndoRecord.EndCustomRecord
        On Error GoTo 0
    End If
    If Err.Number <> 0 Then
        Err.Raise Err.Number, Err.Source, Err.Description
    End If
End Sub

Private Sub DeleteControlsByTag(ByVal doc As Document, ByVal targetTag As String)
    Dim sr As Range
    Dim cur As Range
    Dim idx As Long
    On Error Resume Next
    For Each sr In doc.StoryRanges
        Set cur = sr
        Do While Not cur Is Nothing
            For idx = cur.ContentControls.Count To 1 Step -1
                If CStr(cur.ContentControls(idx).Tag) = targetTag Then
                    cur.ContentControls(idx).Delete True
                End If
            Next idx
            Set cur = cur.NextStoryRange
        Loop
    Next sr
    On Error GoTo 0
End Sub

Private Function FindClusterIndex(ByRef clIds() As String, ByVal clCount As Long, ByVal cid As String) As Long
    Dim k As Long
    For k = 1 To clCount
        If clIds(k) = cid Then
            FindClusterIndex = k
            Exit Function
        End If
    Next k
    FindClusterIndex = 0
End Function

Private Sub WriteRunsToContentControl( _
    ByVal doc As Document, _
    ByVal cc As ContentControl, _
    ByVal flagsPacked As String, _
    ByVal textsPacked As String)

    If Len(textsPacked) = 0 Then Exit Sub

    Dim flagsArr() As String
    Dim textsArr() As String
    flagsArr = Split(flagsPacked, ChrW$(30))
    textsArr = Split(textsPacked, ChrW$(30))

    Dim fullText As String
    Dim i As Long
    fullText = ""
    For i = LBound(textsArr) To UBound(textsArr)
        fullText = fullText & textsArr(i)
    Next i
    If Len(fullText) = 0 Then fullText = "[?]"

    ' Single atomic text assignment prevents Word placeholder-text glitches
    cc.Range.Text = fullText

    ' Reset run-level styling across the control while preserving surrounding font family & size
    On Error Resume Next
    cc.Range.Font.Bold = False
    cc.Range.Font.Italic = False
    cc.Range.Font.Superscript = False
    cc.Range.Font.Subscript = False

    Dim baseStart As Long
    Dim offset As Long
    Dim segLen As Long
    Dim flg As String
    Dim subRng As Range
    baseStart = cc.Range.Start
    offset = 0

    For i = LBound(textsArr) To UBound(textsArr)
        segLen = Len(textsArr(i))
        If segLen > 0 Then
            flg = flagsArr(i)
            If flg <> "000" Then
                Set subRng = cc.Range.Duplicate
                subRng.SetRange Start:=baseStart + offset, End:=baseStart + offset + segLen
                If Mid$(flg, 1, 1) = "B" Then subRng.Font.Bold = True
                If Mid$(flg, 2, 1) = "I" Then subRng.Font.Italic = True
                If Mid$(flg, 3, 1) = "S" Then subRng.Font.Superscript = True
            End If
            offset = offset + segLen
        End If
    Next i
    On Error GoTo 0
End Sub

Private Sub WriteBibliographyToControl( _
    ByVal doc As Document, _
    ByVal bibCC As ContentControl, _
    ByRef bibRunFlags() As String, _
    ByRef bibRunTexts() As String, _
    ByVal entryCount As Long)

    If entryCount <= 0 Then
        bibCC.Range.Text = "(No citations in document yet)"
        Exit Sub
    End If

    Dim fullText As String
    Dim entryStarts() As Long
    ReDim entryStarts(1 To entryCount)

    Dim eIdx As Long
    Dim textsArr() As String
    Dim flagsArr() As String
    Dim j As Long

    fullText = ""
    For eIdx = 1 To entryCount
        If eIdx > 1 Then fullText = fullText & vbCr
        entryStarts(eIdx) = Len(fullText)
        textsArr = Split(bibRunTexts(eIdx), ChrW$(30))
        For j = LBound(textsArr) To UBound(textsArr)
            fullText = fullText & textsArr(j)
        Next j
    Next eIdx

    ' Write full bibliography in one shot, then normalize every paragraph cleanly
    bibCC.Range.Text = fullText

    On Error Resume Next
    Dim p As Paragraph
    For Each p In bibCC.Range.Paragraphs
        p.Style = doc.Styles(WD_STYLE_NORMAL)
        p.LeftIndent = 22
        p.FirstLineIndent = -22
        p.SpaceAfter = 5
        p.Range.Font.Bold = False
        p.Range.Font.Italic = False
        p.Range.Font.Superscript = False
        p.Range.Font.Subscript = False
    Next p

    ' Apply exact Bold / Italic / Superscript formatting for every run in every entry
    Dim baseStart As Long
    Dim offset As Long
    Dim segLen As Long
    Dim flg As String
    Dim subRng As Range
    baseStart = bibCC.Range.Start

    For eIdx = 1 To entryCount
        flagsArr = Split(bibRunFlags(eIdx), ChrW$(30))
        textsArr = Split(bibRunTexts(eIdx), ChrW$(30))
        offset = entryStarts(eIdx)
        For j = LBound(textsArr) To UBound(textsArr)
            segLen = Len(textsArr(j))
            If segLen > 0 Then
                flg = flagsArr(j)
                If flg <> "000" Then
                    Set subRng = bibCC.Range.Duplicate
                    subRng.SetRange Start:=baseStart + offset, End:=baseStart + offset + segLen
                    If Mid$(flg, 1, 1) = "B" Then subRng.Font.Bold = True
                    If Mid$(flg, 2, 1) = "I" Then subRng.Font.Italic = True
                    If Mid$(flg, 3, 1) = "S" Then subRng.Font.Superscript = True
                End If
                offset = offset + segLen
            End If
        Next j
    Next eIdx
    On Error GoTo 0
End Sub

' ==================== Protocol & Pure-ASCII Escaping Helpers ====================

Private Function GetHeaderValue(ByVal payload As String, ByVal keyName As String) As String
    Dim lines() As String
    Dim prefix As String
    Dim i As Long
    prefix = keyName & "="
    lines = Split(Replace(payload, vbCrLf, vbLf), vbLf)
    For i = LBound(lines) To UBound(lines)
        If Left$(lines(i), Len(prefix)) = prefix Then
            GetHeaderValue = Mid$(lines(i), Len(prefix) + 1)
            Exit Function
        End If
    Next i
    GetHeaderValue = ""
End Function

Private Function EscapeField(ByVal s As String) As String
    Dim r As String
    r = Replace(s, "\", "\\")
    r = Replace(r, vbCrLf, "\n")
    r = Replace(r, vbCr, "\n")
    r = Replace(r, vbLf, "\n")
    r = Replace(r, vbTab, "\t")
    EscapeField = r
End Function

Private Function UnescapeText(ByVal s As String) As String
    Dim outStr As String
    Dim i As Long
    Dim n As Long
    Dim ch As String
    Dim nxt As String
    Dim hex4 As String

    n = Len(s)
    i = 1
    outStr = ""
    Do While i <= n
        ch = Mid$(s, i, 1)
        If ch = "\" And i < n Then
            nxt = Mid$(s, i + 1, 1)
            Select Case nxt
                Case "\"
                    outStr = outStr & "\"
                    i = i + 2
                Case "n"
                    outStr = outStr & vbLf
                    i = i + 2
                Case "t"
                    outStr = outStr & vbTab
                    i = i + 2
                Case "u"
                    If i + 5 <= n Then
                        hex4 = Mid$(s, i + 2, 4)
                        outStr = outStr & ChrW$(CLng("&H" & hex4))
                        i = i + 6
                    Else
                        outStr = outStr & ch
                        i = i + 1
                    End If
                Case Else
                    outStr = outStr & nxt
                    i = i + 2
            End Select
        Else
            outStr = outStr & ch
            i = i + 1
        End If
    Loop
    UnescapeText = outStr
End Function

' ==================== Cross-Platform Localhost HTTP (Windows & macOS) ====================

Private Function HttpGetAscii(ByVal url As String) As String
    HttpGetAscii = ""
    On Error GoTo FailGet
#If Mac Then
    Dim cmd As String
    cmd = "do shell script ""curl -sS --max-time 3 " & ShellQuote(url) & """"
    HttpGetAscii = MacScript(cmd)
#Else
    Dim req As Object
    Set req = CreateObject("WinHttp.WinHttpRequest.5.1")
    req.SetTimeouts 1500, 1500, 3000, 4000
    req.Open "GET", url, False
    req.Send
    If req.Status = 200 Then
        HttpGetAscii = CStr(req.ResponseText)
    End If
#End If
    Exit Function
FailGet:
    HttpGetAscii = ""
End Function

Private Function HttpPostAscii(ByVal url As String, ByVal body As String) As String
    HttpPostAscii = ""
    On Error GoTo FailPost
#If Mac Then
    Dim tmpPath As String
    tmpPath = "/tmp/iterlit_word_req.txt"
    Dim fNum As Integer
    fNum = FreeFile
    Open tmpPath For Output As #fNum
    Print #fNum, body;
    Close #fNum
    Dim cmd As String
    cmd = "do shell script ""curl -sS --max-time 4 -X POST -H 'Content-Type: text/plain; charset=utf-8' --data-binary @" & tmpPath & " " & ShellQuote(url) & """"
    HttpPostAscii = MacScript(cmd)
#Else
    Dim req As Object
    Set req = CreateObject("WinHttp.WinHttpRequest.5.1")
    req.SetTimeouts 1500, 1500, 3000, 4000
    req.Open "POST", url, False
    req.SetRequestHeader "Content-Type", "text/plain; charset=utf-8"
    req.Send body
    If req.Status = 200 Then
        HttpPostAscii = CStr(req.ResponseText)
    End If
#End If
    Exit Function
FailPost:
    HttpPostAscii = ""
End Function

#If Mac Then
Private Function ShellQuote(ByVal s As String) As String
    ShellQuote = "'" & Replace(s, "'", "'\''") & "'"
End Function
#End If
