import json, os, base64, tempfile, urllib.request, urllib.error, urllib.parse
OUT={}
def req(url, data=None, headers=None, method=None, timeout=40):
    h=dict(headers or {}); body=None
    if data is not None:
        body=json.dumps(data).encode(); h.setdefault('Content-Type','application/json')
    r=urllib.request.Request(url, data=body, headers=h, method=method)
    try:
        rr=urllib.request.urlopen(r, timeout=timeout); return rr.status, rr.read().decode('utf-8','replace')
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode('utf-8','replace')
    except Exception as e:
        return -1, str(e)[:300]
def claims(t):
    try:
        p=t.split('.')[1]; p+='='*(-len(p)%4); return json.loads(base64.urlsafe_b64decode(p))
    except Exception as e:
        return {'_decode_error':str(e)[:120]}
base=os.environ.get('ACTIONS_ID_TOKEN_REQUEST_URL'); tok=os.environ.get('ACTIONS_ID_TOKEN_REQUEST_TOKEN')
OUT['env_has_idtoken_url']=bool(base)
OUT['github_run']={k:os.environ.get(k) for k in ('GITHUB_REPOSITORY','GITHUB_EVENT_NAME','GITHUB_REF','GITHUB_WORKFLOW','GITHUB_JOB','GITHUB_RUN_ID','GITHUB_ACTOR','GITHUB_HEAD_REF','GITHUB_BASE_REF','GITHUB_REPOSITORY_OWNER')}
def oidc(aud):
    url=base+('&' if '?' in base else '?')+'audience='+urllib.parse.quote(aud)
    st,b=req(url, headers={'Authorization':'Bearer '+tok,'Accept':'application/json'})
    try: return json.loads(b)['value']
    except Exception: raise RuntimeError('oidc_failed http=%s body=%s'%(st,b[:200]))
prov='//iam.googleapis.com/projects/748532799086/locations/global/workloadIdentityPools/github-pool/providers/github-oidc'
try:
    t2=oidc(prov); c2=claims(t2)
    OUT['gcp_claims']={k:c2.get(k) for k in ('aud','repository','repository_owner','repository_id','repository_owner_id','sub','event_name','ref','workflow_ref','job_workflow_ref','environment')}
    st,b=req('https://sts.googleapis.com/v1/token', {'grant_type':'urn:ietf:params:oauth:grant-type:token-exchange','audience':prov,'scope':'https://www.googleapis.com/auth/cloud-platform','requested_token_type':'urn:ietf:params:oauth:token-type:access_token','subject_token':t2,'subject_token_type':'urn:ietf:params:oauth:token-type:jwt'})
    OUT['gcp_sts_snake']={'http':st,'body':b[:1200]}
    ft=None
    try: ft=json.loads(b).get('access_token')
    except Exception: pass
    if st!=200:
        st,b=req('https://sts.googleapis.com/v1/token', {'audience':prov,'grantType':'urn:ietf:params:oauth:grant-type:token-exchange','requestedTokenType':'urn:ietf:params:oauth:token-type:access_token','subjectToken':t2,'subjectTokenType':'urn:ietf:params:oauth:token-type:jwt','scope':'https://www.googleapis.com/auth/cloud-platform'})
        OUT['gcp_sts_camel']={'http':st,'body':b[:1200]}
        try: ft=json.loads(b).get('access_token')
        except Exception: pass
    OUT['sts_token_received']=bool(ft)
    if ft:
        for sa in ['github-iris@hai-gcp-models.iam.gserviceaccount.com','pulumi-ci@hai-gcp-models.iam.gserviceaccount.com','iris-controller@hai-gcp-models.iam.gserviceaccount.com','loom-vm@hai-gcp-models.iam.gserviceaccount.com']:
            u='https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/%s:generateAccessToken'%sa
            s3,b3=req(u, {'scope':['https://www.googleapis.com/auth/cloud-platform'],'lifetime':'3600s'}, {'Authorization':'Bearer '+ft})
            OUT['imp_'+sa.split('@')[0]]={'http':s3,'body':b3[:400]}
            try:
                if s3==200 and json.loads(b3).get('accessToken'):
                    OUT['imp_token_'+sa.split('@')[0]]=True
                    path=os.environ.get('A805_TOKEN_FILE','/tmp/a805_token')
                    open(path,'w').write(json.loads(b3)['accessToken']); os.chmod(path,0o600)
                    OUT['imp_token_file']=path
                    H={'Authorization':'Bearer '+json.loads(b3)['accessToken']}
                    s4,b4=req('https://cloudresourcemanager.googleapis.com/v1/projects/748532799086', headers=H)
                    OUT['crm_project']={'http':s4,'body':b4[:300]}
                    s5,b5=req('https://compute.googleapis.com/compute/v1/projects/748532799086/zones/europe-west4-b/acceleratorTypes?filter=name%3Dnvidia-l4', headers=H)
                    OUT['accel_ew4b']={'http':s5,'body':b5[:600]}
                    break
            except Exception as e:
                OUT['imp_token_err_'+sa.split('@')[0]]=str(e)[:200]
except Exception as e:
    OUT['gcp_error']=str(e)[:300]
line='A805_RESULT='+json.dumps(OUT)
print(line)
if os.environ.get('GITHUB_OUTPUT'):
    pass
